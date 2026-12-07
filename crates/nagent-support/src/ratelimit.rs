//! Shared bookkeeping for the in-process rate limiters.
//!
//! The bucket math itself is delegated to the `governor` crate (GCRA —
//! crate-swap catalogue item 1): each limiter below owns a
//! [`BucketMap`] (a per-key governor rate limiter) and only layers
//! policy on top — loopback bypass, per-family diagnostics,
//! exponential backoff.
//!
//! - `nagent_server::rate_limit::RateLimiter` — per-source-IP bucket
//!   for LLM traffic (capacity == `tokens_per_minute` per minute).
//! - `nagent_server::auth::login_rate_limit::LoginRateLimiter` — three
//!   bucket families for login attempts (`(email, ip)`, per-email,
//!   per-IP) with exponential backoff on deny.
//! - `nagent_voice_service::rate_limit::RateLimiter` — per-source-IP
//!   bucket for STT WebSocket traffic.
//!
//! What stays hand-rolled here:
//!
//! - [`SweepClock`] throttles the eviction sweep so it runs at most
//!   once every N operations. governor's keyed limiters spawn no
//!   background GC task; [`BucketMap::sweep`] drives governor's
//!   `retain_recent` from this clock so the eviction cadence stays
//!   deterministic.
//! - [`BackoffBucketMap`] adds the exponential-backoff deny streak the
//!   login limiter needs on top of the plain GCRA decision (governor
//!   has no backoff concept).

use std::hash::Hash;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use governor::clock::MonotonicClock;
use governor::nanos::Nanos;
use governor::state::keyed::ShrinkableKeyedStateStore;
use governor::state::{InMemoryState, StateStore};
use governor::{Quota, RateLimiter};

/// Default interval between eviction sweeps, expressed as a count
/// of `check`-class operations. Both existing limiters use this
/// value; it is exposed as a `pub` constant so the per-crate
/// callers can reference it.
pub const DEFAULT_SWEEP_EVERY: u64 = 1024;

/// Atomic counter that gates a periodic sweep.
///
/// Bumped once per `check`-class operation; [`SweepClock::tick`]
/// returns `true` exactly once every `sweep_every` calls so the
/// caller can run a sweep. Cheap to clone (`Arc`-backed via the
/// owning limiter).
#[derive(Debug, Default)]
pub struct SweepClock {
    ops_since_sweep: AtomicU64,
}

impl SweepClock {
    pub fn new() -> Self {
        Self {
            ops_since_sweep: AtomicU64::new(0),
        }
    }

    /// Increment the counter; return `true` when the caller should
    /// run a sweep (every `sweep_every` calls).
    pub fn tick(&self, sweep_every: u64) -> bool {
        if sweep_every == 0 {
            // Defensive: a 0 sweep_every would cause a divide-by-zero
            // and trigger a sweep on every call. We treat it as "no
            // automatic sweeping" so a misconfiguration does not
            // stall the request hot path on map retention.
            return false;
        }
        let n = self.ops_since_sweep.fetch_add(1, Ordering::Relaxed);
        n % sweep_every == sweep_every - 1
    }

    /// Reset the counter so the next `tick` is at the beginning of
    /// the cycle. Test-only hook; production code drives the
    /// counter from the hot path.
    #[cfg(test)]
    pub fn reset(&self) {
        self.ops_since_sweep.store(0, Ordering::Relaxed);
    }
}

/// Outcome of a single bucket check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketDecision {
    /// The bucket had budget for one more cell; one has been consumed.
    Allow,
    /// The bucket was exhausted; `retry_after` is the wall-clock wait
    /// before one more cell conforms at the configured rate.
    /// `u64::MAX / 2` signals an effectively-infinite wait when the
    /// policy is configured at zero cells per period.
    Deny { retry_after: Duration },
}

/// Build a governor quota of `max_burst` cells replenishing fully
/// every `period`. Returns `None` when `max_burst == 0` — governor
/// requires a non-zero burst, so a zero budget is a deny-all policy
/// handled by the caller.
fn quota(max_burst: u32, period: Duration) -> Option<Quota> {
    let nz = NonZeroU32::new(max_burst)?;
    // One cell per `period / max_burst`; clamp to 1 ns so a huge burst
    // over a tiny period does not collapse to a zero replenish
    // interval (which `Quota::with_period` rejects).
    let per_cell = period / max_burst;
    let per_cell = if per_cell.is_zero() {
        Duration::from_nanos(1)
    } else {
        per_cell
    };
    Quota::with_period(per_cell).map(|q| q.allow_burst(nz))
}

/// Shared handle to a governor keyed state store.
///
/// `DashMapStateStore<K>` is a plain `DashMap<K, InMemoryState>`, but
/// `RateLimiter::new` takes the store by value — so to keep a second
/// handle (for per-key `reset` and `len`), the map lives behind an
/// `Arc` and this newtype forwards the two governor traits to it.
#[derive(Clone)]
struct SharedKeyedState<K> {
    map: Arc<DashMap<K, InMemoryState>>,
}

impl<K: Eq + Hash + Clone> SharedKeyedState<K> {
    fn new() -> Self {
        Self {
            map: Arc::new(DashMap::new()),
        }
    }
}

impl<K: Eq + Hash + Clone> StateStore for SharedKeyedState<K> {
    type Key = K;

    fn measure_and_replace<T, F, E>(&self, key: &K, f: F) -> Result<T, E>
    where
        F: Fn(Option<Nanos>) -> Result<(T, Nanos), E>,
    {
        <DashMap<K, InMemoryState> as StateStore>::measure_and_replace(&*self.map, key, f)
    }
}

impl<K: Eq + Hash + Clone> ShrinkableKeyedStateStore<K> for SharedKeyedState<K> {
    fn retain_recent(&self, drop_below: Nanos) {
        <DashMap<K, InMemoryState> as ShrinkableKeyedStateStore<K>>::retain_recent(
            &self.map, drop_below,
        );
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

type GovernorLimiter<K> = RateLimiter<K, SharedKeyedState<K>, MonotonicClock>;

/// Per-key rate-limit bucket map backed by governor's GCRA engine.
///
/// `max` cells per `period`: a fresh key allows a burst of `max`,
/// then one cell per `period / max` (continuous refill) — the same
/// "capacity == rate" shape the hand-rolled token bucket had, and a
/// deny reports exactly the wait until one more cell refills.
///
/// A zero `max` is a deny-all policy: every check returns
/// [`BucketDecision::Deny`] with an effectively-infinite `retry_after`.
///
/// Idle eviction is manual: call [`Self::sweep`] (gated by
/// [`Self::should_sweep`]) to drop keys whose state is
/// indistinguishable from a fresh key (fully refilled).
pub struct BucketMap<K: Eq + Hash + Clone> {
    limiter: Option<GovernorLimiter<K>>,
    state: SharedKeyedState<K>,
    sweep: SweepClock,
    sweep_every: u64,
}

impl<K: Eq + Hash + Clone> BucketMap<K> {
    /// Build an empty bucket map allowing `max` cells per `period`,
    /// with the default sweep cadence ([`DEFAULT_SWEEP_EVERY`]).
    pub fn new(max: u32, period: Duration) -> Self {
        Self::with_sweep_every(max, period, DEFAULT_SWEEP_EVERY)
    }

    /// Build an empty bucket map with a custom sweep cadence.
    pub fn with_sweep_every(max: u32, period: Duration, sweep_every: u64) -> Self {
        let state = SharedKeyedState::new();
        let limiter = quota(max, period)
            .map(|q| RateLimiter::new(q, state.clone(), MonotonicClock) as GovernorLimiter<K>);
        Self {
            limiter,
            state,
            sweep: SweepClock::new(),
            sweep_every,
        }
    }

    /// Try to consume one cell for `key`.
    pub fn check(&self, key: &K) -> BucketDecision {
        let Some(limiter) = &self.limiter else {
            return BucketDecision::Deny {
                retry_after: Duration::from_secs(u64::MAX / 2),
            };
        };
        match limiter.check_key(key) {
            Ok(()) => BucketDecision::Allow,
            Err(not_until) => BucketDecision::Deny {
                retry_after: not_until.wait_time_from(Instant::now()),
            },
        }
    }

    /// Periodic-sweep gate. Returns `true` when the caller should
    /// run a sweep this call (every `sweep_every` ops).
    pub fn should_sweep(&self) -> bool {
        self.sweep.tick(self.sweep_every)
    }

    /// Drive the eviction sweep: drops every key whose GCRA state is
    /// indistinguishable from a fresh key (bucket fully refilled).
    /// Returns the number of keys removed.
    pub fn sweep(&self) -> usize {
        let before = self.len();
        if let Some(limiter) = &self.limiter {
            limiter.retain_recent();
        }
        before - self.len()
    }

    /// Number of live keys. Surfaced for tests + diagnostics.
    pub fn len(&self) -> usize {
        self.state.len()
    }

    pub fn is_empty(&self) -> bool {
        self.state.is_empty()
    }

    /// Whether `key` currently has a bucket.
    pub fn contains(&self, key: &K) -> bool {
        self.state.map.contains_key(key)
    }

    /// Drop the bucket for `key`, so the next check starts from a
    /// fresh full burst. Used by the login limiter's reset path.
    pub fn reset(&self, key: &K) {
        self.state.map.remove(key);
    }
}

impl<K: Eq + Hash + Clone> std::fmt::Debug for BucketMap<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BucketMap")
            .field("len", &self.len())
            .field("sweep_every", &self.sweep_every)
            .field("deny_all", &self.limiter.is_none())
            .finish()
    }
}

/// A [`BucketMap`] with an exponential-backoff deny streak on top.
///
/// Each consecutive deny doubles the reported `retry_after` once the
/// streak crosses `backoff_after`, capped at `max_backoff` so a
/// long-running attacker cannot permanently lock themselves out. A
/// single Allow (or [`Self::reset`]) clears the streak.
pub struct BackoffBucketMap<K: Eq + Hash + Clone> {
    buckets: BucketMap<K>,
    streaks: DashMap<K, u32>,
    backoff_after: u32,
    max_backoff: Duration,
}

impl<K: Eq + Hash + Clone> BackoffBucketMap<K> {
    /// `max` cells per `period`; backoff kicks in after
    /// `backoff_after` consecutive denies and is capped at
    /// `max_backoff`.
    pub fn new(max: u32, period: Duration, backoff_after: u32, max_backoff: Duration) -> Self {
        Self {
            buckets: BucketMap::new(max, period),
            streaks: DashMap::new(),
            backoff_after,
            max_backoff,
        }
    }

    /// Look up + consume (or deny) one cell for `key`, inflating the
    /// reported wait by the backoff streak.
    pub fn check(&self, key: &K) -> BucketDecision {
        match self.buckets.check(key) {
            BucketDecision::Allow => {
                self.streaks.remove(key);
                BucketDecision::Allow
            }
            BucketDecision::Deny { retry_after } => {
                let mut streak = self.streaks.entry(key.clone()).or_insert(0);
                // Same curve as the historical windowed bucket: the
                // multiplier is 2^(streak - (backoff_after - 1)), and
                // the base is floored at 1 s so the client never spins.
                let exp = streak
                    .saturating_sub(self.backoff_after.saturating_sub(1))
                    .min(20);
                let multiplier = 1u64.checked_shl(exp).unwrap_or(u64::MAX);
                let base = retry_after.as_secs().max(1);
                let inflated = base
                    .saturating_mul(multiplier)
                    .min(self.max_backoff.as_secs());
                *streak = streak.saturating_add(1);
                BucketDecision::Deny {
                    retry_after: Duration::from_secs(inflated),
                }
            }
        }
    }

    /// Increment the deny streak for `key` without consuming a cell.
    /// Used by the login limiter to keep every bucket family in
    /// lock-step backoff when any one of them denies.
    pub fn bump_deny(&self, key: &K) {
        let mut streak = self.streaks.entry(key.clone()).or_insert(0);
        *streak = streak.saturating_add(1);
    }

    /// Drop both the bucket and the streak for `key`.
    pub fn reset(&self, key: &K) {
        self.buckets.reset(key);
        self.streaks.remove(key);
    }

    /// Periodic-sweep gate, forwarded to the inner map.
    pub fn should_sweep(&self) -> bool {
        self.buckets.should_sweep()
    }

    /// Evict fully-refilled buckets and their matching streak entries.
    /// Returns the number of buckets removed.
    pub fn sweep(&self) -> usize {
        let removed = self.buckets.sweep();
        self.streaks.retain(|k, _| self.buckets.contains(k));
        removed
    }

    /// Number of live buckets. Surfaced for tests + diagnostics.
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }
}

impl<K: Eq + Hash + Clone> std::fmt::Debug for BackoffBucketMap<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackoffBucketMap")
            .field("len", &self.len())
            .field("backoff_after", &self.backoff_after)
            .field("max_backoff", &self.max_backoff)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_returns_true_every_sweep_every_calls() {
        let clock = SweepClock::new();
        // First 1023 calls must not trigger a sweep.
        for i in 0..1023 {
            assert!(
                !clock.tick(1024),
                "tick #{i} should not trigger a sweep (1024 calls / sweep)"
            );
        }
        // The 1024th call (n = 1023) is the trigger.
        assert!(
            clock.tick(1024),
            "tick #1024 (n = 1023) must trigger the sweep"
        );
        // 1025th call (n = 1024 after wrap) does not.
        assert!(!clock.tick(1024));
    }

    #[test]
    fn tick_with_zero_sweep_every_is_a_no_op() {
        // Defensive: a misconfigured sweep_every = 0 must NOT cause
        // every call to trigger a sweep (that would stall the hot
        // path on map retention).
        let clock = SweepClock::new();
        for _ in 0..10 {
            assert!(!clock.tick(0));
        }
    }

    #[test]
    fn reset_starts_a_fresh_cycle() {
        let clock = SweepClock::new();
        for _ in 0..1023 {
            clock.tick(1024);
        }
        clock.reset();
        // First call after reset is n = 0, no sweep.
        assert!(!clock.tick(1024));
    }

    #[test]
    fn fresh_key_allows_burst_then_denies() {
        // 3 cells per 60 s → one cell per 20 s.
        let map = BucketMap::<u32>::new(3, Duration::from_secs(60));
        for _ in 0..3 {
            assert_eq!(map.check(&1), BucketDecision::Allow);
        }
        match map.check(&1) {
            BucketDecision::Deny { retry_after } => {
                // One cell refills after ~20 s.
                assert!(
                    retry_after > Duration::ZERO && retry_after <= Duration::from_secs(20),
                    "retry_after out of band: {retry_after:?}"
                );
            }
            other => panic!("4th check must deny, got {other:?}"),
        }
    }

    #[test]
    fn zero_max_denies_everything() {
        let map = BucketMap::<u32>::new(0, Duration::from_secs(60));
        match map.check(&1) {
            BucketDecision::Deny { retry_after } => {
                assert_eq!(retry_after, Duration::from_secs(u64::MAX / 2));
            }
            other => panic!("zero budget must deny, got {other:?}"),
        }
    }

    #[test]
    fn keys_are_independent() {
        let map = BucketMap::<u32>::new(1, Duration::from_secs(60));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert!(matches!(map.check(&1), BucketDecision::Deny { .. }));
        // Key 2 has its own full bucket.
        assert_eq!(map.check(&2), BucketDecision::Allow);
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn refill_allows_again_after_one_interval() {
        // 1 cell per 50 ms.
        let map = BucketMap::<u32>::new(1, Duration::from_millis(50));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert!(matches!(map.check(&1), BucketDecision::Deny { .. }));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            map.check(&1),
            BucketDecision::Allow,
            "one replenish interval must refill one cell"
        );
    }

    #[test]
    fn reset_drops_the_key() {
        let map = BucketMap::<u32>::new(1, Duration::from_secs(60));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert_eq!(map.len(), 1);
        map.reset(&1);
        assert_eq!(map.len(), 0);
        assert!(map.is_empty());
        // Fresh burst after reset.
        assert_eq!(map.check(&1), BucketDecision::Allow);
    }

    #[test]
    fn sweep_keeps_recent_keys_and_drops_refilled_ones() {
        // 2 cells per 200 ms → one cell per 100 ms.
        let map = BucketMap::<u32>::new(2, Duration::from_millis(200));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert_eq!(map.check(&2), BucketDecision::Allow);
        // Just used: nothing is indistinguishable from fresh yet.
        assert_eq!(map.sweep(), 0);
        assert_eq!(map.len(), 2);
        // Past the full refill window: both keys are fully refilled,
        // so the sweep drops them.
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(map.sweep(), 2);
        assert!(map.is_empty());
    }

    #[test]
    fn backoff_inflates_then_caps() {
        // 1 cell per 100 ms, backoff after 2 denies, cap 10 s.
        let map =
            BackoffBucketMap::<u32>::new(1, Duration::from_millis(100), 2, Duration::from_secs(10));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        let mut last = 0u64;
        for _ in 0..6 {
            match map.check(&1) {
                BucketDecision::Deny { retry_after } => {
                    let secs = retry_after.as_secs();
                    assert!(
                        secs >= last,
                        "retry must not shrink (was {last}, now {secs})"
                    );
                    assert!(secs <= 10, "retry must respect the cap, got {secs}");
                    last = secs;
                }
                other => panic!("expected Deny, got {other:?}"),
            }
        }
        assert!(
            last > 1,
            "backoff must have inflated past the base, got {last}"
        );
    }

    #[test]
    fn backoff_allow_resets_the_streak() {
        // 1 cell per 100 ms; after the refill, an Allow wipes the
        // streak so the next deny is back at the base level.
        let map = BackoffBucketMap::<u32>::new(
            1,
            Duration::from_millis(100),
            1,
            Duration::from_secs(3600),
        );
        assert_eq!(map.check(&1), BucketDecision::Allow);
        // Stack a couple of denies (base = 1 s floored).
        for _ in 0..3 {
            assert!(matches!(map.check(&1), BucketDecision::Deny { .. }));
        }
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        match map.check(&1) {
            BucketDecision::Deny { retry_after } => {
                // Base level again: 1 s, not inflated.
                assert_eq!(retry_after, Duration::from_secs(1));
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn backoff_reset_clears_bucket_and_streak() {
        let map =
            BackoffBucketMap::<u32>::new(1, Duration::from_secs(60), 1, Duration::from_secs(3600));
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert!(matches!(map.check(&1), BucketDecision::Deny { .. }));
        map.reset(&1);
        assert_eq!(map.len(), 0);
        // Fresh burst, and the next deny is at the base level.
        assert_eq!(map.check(&1), BucketDecision::Allow);
        match map.check(&1) {
            BucketDecision::Deny { retry_after } => {
                assert!(
                    retry_after.as_secs() <= 60,
                    "post-reset deny must be at base level, got {retry_after:?}"
                );
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn bump_deny_inflates_the_next_deny_without_consuming() {
        let plain =
            BackoffBucketMap::<u32>::new(1, Duration::from_secs(60), 1, Duration::from_secs(3600));
        let bumped =
            BackoffBucketMap::<u32>::new(1, Duration::from_secs(60), 1, Duration::from_secs(3600));
        for m in [&plain, &bumped] {
            assert_eq!(m.check(&1), BucketDecision::Allow);
        }
        bumped.bump_deny(&1);
        let plain_retry = match plain.check(&1) {
            BucketDecision::Deny { retry_after } => retry_after.as_secs(),
            other => panic!("expected Deny, got {other:?}"),
        };
        let bumped_retry = match bumped.check(&1) {
            BucketDecision::Deny { retry_after } => retry_after.as_secs(),
            other => panic!("expected Deny, got {other:?}"),
        };
        assert!(
            bumped_retry > plain_retry,
            "bump_deny must inflate the next deny ({bumped_retry} <= {plain_retry})"
        );
    }

    #[test]
    fn sweep_drops_streak_entries_of_evicted_keys() {
        let map = BackoffBucketMap::<u32>::new(
            1,
            Duration::from_millis(100),
            1,
            Duration::from_secs(3600),
        );
        assert_eq!(map.check(&1), BucketDecision::Allow);
        assert!(matches!(map.check(&1), BucketDecision::Deny { .. }));
        assert_eq!(map.streaks.len(), 1);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(map.sweep(), 1);
        assert_eq!(map.streaks.len(), 0);
    }
}
