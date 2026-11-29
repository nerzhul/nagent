//! Bounded map with per-entry TTL.
//!
//! The canonical in-memory store for every map reachable from an
//! unauthenticated or low-privilege request — passkey ceremonies,
//! OAuth state, chat-session bindings, the credentials cache, STT
//! sessions (plan R2). Storage and read-time expiry are backed by
//! [`moka::sync::Cache`], which replaced the hand-rolled `DashMap` +
//! sweep machinery. Known pitfall: moka's expiration timer wheel has
//! ~1 s tiers and its `iter()` hides already-expired entries, so its
//! own `time_to_live` cannot enforce (or account for) sub-second
//! TTLs — expiry is therefore enforced entirely by this wrapper's
//! `Entry::expires_at`, checked on read and removed by the sweeps.
//! moka provides the sharded storage, invalidation and pending-task
//! accounting.
//!
//! Two knobs keep the memory footprint bounded:
//!
//! - A per-entry TTL — an entry whose `expires_at` is in the past is
//!   invisible to reads and removed on the next sweep.
//! - A hard `max_entries` cap — when an `insert` would exceed the
//!   cap, the oldest live entry is dropped to make room. The cap
//!   policy stays in this wrapper (moka's own capacity eviction is
//!   frequency-based, not oldest-first) so the observable behaviour
//!   is unchanged.
//!
//! ## Sweep strategy
//!
//! Sweeps are **opportunistic on insert** (one sweep pass before
//! the cap check) plus **periodic** via [`TtlMap::sweep_expired`].
//! Callers should drive the periodic sweep from their own
//! background task; this map deliberately does not spawn one of
//! its own because every existing caller already has a
//! per-subsystem background loop.

use std::time::{Duration, Instant};

use moka::sync::Cache;

/// Outcome of [`TtlMap::insert`]. Tells the caller whether the map
/// had to evict anything to make room for the new value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    /// The new value was inserted; nothing was evicted.
    Inserted,
    /// At least one expired entry was evicted by the opportunistic
    /// sweep; the new value was inserted.
    EvictedExpired,
    /// The hard cap was reached; the oldest live entry was dropped
    /// to make room. (If a pre-sweep also evicted expired entries,
    /// `EvictedOldest` wins so the caller can react to the cap hit.)
    EvictedOldest,
}

/// One live entry. `expires_at` is set at insert / update time; reads
/// and the opportunistic sweep + [`TtlMap::sweep_expired`] compare it
/// against `Instant::now()`.
#[derive(Debug, Clone)]
struct Entry<V> {
    value: V,
    expires_at: Instant,
}

/// Bounded `K -> V` map with per-entry TTL.
pub struct TtlMap<K, V> {
    inner: Cache<K, Entry<V>>,
    ttl: Duration,
    max_entries: usize,
}

impl<K, V> TtlMap<K, V>
where
    K: Eq + std::hash::Hash + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// Construct a new map. `max_entries` of `0` is rejected —
    /// the map exists to bound memory, so a zero cap would defeat
    /// the point.
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        assert!(max_entries > 0, "TtlMap requires max_entries > 0");
        Self {
            // No moka `time_to_live` here on purpose: see the module
            // doc — the wrapper owns expiry via `Entry::expires_at`.
            inner: Cache::builder().build(),
            ttl,
            max_entries,
        }
    }

    /// TTL applied to every fresh entry (and to entries updated via
    /// [`Self::insert`] with the same key).
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Maximum number of live entries before the cap kicks in.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Insert `value` under `key`, returning the outcome of the
    /// eviction passes (existing entries with the same key are
    /// overwritten; their TTL is reset).
    ///
    /// Side effects, in order:
    ///
    /// 1. Opportunistic sweep: remove every entry whose TTL has
    ///    elapsed.
    /// 2. Cap enforcement: while the map is at the cap, drop the
    ///    oldest live entry by `expires_at`.
    /// 3. Insert the new value with a fresh `expires_at = now + ttl`.
    pub fn insert(&self, key: K, value: V) -> InsertOutcome {
        let now = Instant::now();

        // Update of an existing key: no cap concern, no eviction.
        // `contains_key` is a non-recording probe, so this check
        // does not perturb moka's access statistics.
        if self.inner.contains_key(&key) {
            self.inner.insert(
                key,
                Entry {
                    value,
                    expires_at: now + self.ttl,
                },
            );
            return InsertOutcome::Inserted;
        }

        let evicted_expired = self.sweep_expired_at(now);

        // Cap enforcement. The pre-insert loop converges under
        // contention — even if N threads race past the check, each
        // thread's loop evicts until the count is below the cap.
        let mut cap_hit = false;
        while self.live_count() >= self.max_entries {
            self.evict_oldest();
            cap_hit = true;
        }

        self.inner.insert(
            key,
            Entry {
                value,
                expires_at: now + self.ttl,
            },
        );

        if cap_hit {
            InsertOutcome::EvictedOldest
        } else if evicted_expired > 0 {
            InsertOutcome::EvictedExpired
        } else {
            InsertOutcome::Inserted
        }
    }

    /// Read `key`. Returns `None` if the entry is absent or has
    /// expired (in the latter case it is removed from the map).
    /// The value is cloned — `TtlMap` does not expose interior
    /// references.
    pub fn get(&self, key: &K) -> Option<V> {
        let now = Instant::now();
        let entry = self.inner.get(key)?;
        if entry.expires_at <= now {
            self.inner.invalidate(key);
            return None;
        }
        Some(entry.value)
    }

    /// Remove `key` regardless of its TTL. Returns the removed
    /// value, or `None` if the key was absent.
    pub fn remove(&self, key: &K) -> Option<V> {
        let entry = self.inner.get(key)?;
        self.inner.invalidate(key);
        Some(entry.value)
    }

    /// Number of live entries (including ones whose TTL has just
    /// elapsed but have not been swept yet — sweep on demand with
    /// [`Self::sweep_expired`] if you need an exact count).
    pub fn len(&self) -> usize {
        self.live_count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drop every entry, running each value through its `Drop`
    /// impl (which zeroises the backing buffer when the value
    /// type participates in `zeroize`). The intended caller is a
    /// `Drop` impl on an outer type holding sensitive values —
    /// e.g. the per-request `SecretCache` in `nagent-agents`.
    /// O(n) over the live set.
    pub fn clear(&self) {
        self.inner.invalidate_all();
        self.inner.run_pending_tasks();
    }

    /// Remove every entry whose TTL has elapsed. Returns the number
    /// of entries removed. Cheap to call from a periodic background
    /// task; the cost is `O(n)` over the live set.
    pub fn sweep_expired(&self) -> usize {
        self.sweep_expired_at(Instant::now())
    }

    /// Entry count with expired / invalidated entries physically
    /// removed. The sweep runs first (moka's timer wheel is too
    /// coarse to evict sub-second TTLs promptly), then moka's
    /// pending tasks so `entry_count` is exact.
    fn live_count(&self) -> usize {
        self.sweep_expired_at(Instant::now());
        self.inner.run_pending_tasks();
        self.inner.entry_count() as usize
    }

    fn sweep_expired_at(&self, now: Instant) -> usize {
        // Collect the dead keys first: `iter` clones entries out of
        // the shards, and invalidating while iterating could stall
        // on a shard lock.
        let dead: Vec<K> = self
            .inner
            .iter()
            .filter(|(_, entry)| entry.expires_at <= now)
            .map(|(key, _)| key.as_ref().clone())
            .collect();
        let evicted = dead.len();
        for key in dead {
            self.inner.invalidate(&key);
        }
        evicted
    }

    fn evict_oldest(&self) {
        // Walk the live set, find the entry with the smallest
        // `expires_at` (== the oldest insert), then remove it.
        // O(n) but only runs when the cap is hit, which is by
        // definition an exceptional condition.
        let oldest = self
            .inner
            .iter()
            .map(|(key, entry)| (entry.expires_at, key.as_ref().clone()))
            .min_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, key)) = oldest {
            self.inner.invalidate(&key);
        }
    }
}

impl<K, V> std::fmt::Debug for TtlMap<K, V>
where
    K: Eq + std::hash::Hash + Clone + Send + Sync + 'static + std::fmt::Debug,
    V: Clone + Send + Sync + 'static + std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtlMap")
            .field("len", &self.len())
            .field("max_entries", &self.max_entries)
            .field("ttl", &self.ttl)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ttl() -> Duration {
        Duration::from_millis(50)
    }

    #[test]
    fn insert_and_get_round_trip() {
        let map = TtlMap::<u32, &'static str>::new(ttl(), 8);
        assert_eq!(map.insert(1, "a"), InsertOutcome::Inserted);
        assert_eq!(map.get(&1), Some("a"));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn insert_overwrites_existing_key_without_eviction() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        assert_eq!(map.insert(1, 10), InsertOutcome::Inserted);
        assert_eq!(map.insert(1, 20), InsertOutcome::Inserted);
        assert_eq!(map.get(&1), Some(20));
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn get_returns_none_after_ttl() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        map.insert(1, 10);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(map.get(&1), None);
        // The expired entry is removed by the get itself.
        assert!(map.is_empty());
    }

    #[test]
    fn remove_drops_entry() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        map.insert(1, 10);
        assert_eq!(map.remove(&1), Some(10));
        assert_eq!(map.remove(&1), None);
        assert!(map.is_empty());
    }

    #[test]
    fn sweep_expired_drops_only_dead_entries() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        map.insert(1, 10);
        std::thread::sleep(Duration::from_millis(80));
        // No fresh insert here, so the opportunistic sweep on
        // `insert` cannot run ahead of `sweep_expired`.
        assert_eq!(map.sweep_expired(), 1);
        assert!(map.is_empty());

        // A live entry survives a sweep.
        map.insert(2, 20);
        assert_eq!(map.sweep_expired(), 0);
        assert_eq!(map.get(&2), Some(20));
    }

    #[test]
    fn clear_drops_every_entry_immediately() {
        let map = TtlMap::<u32, &str>::new(ttl(), 4);
        map.insert(1, "a");
        map.insert(2, "b");
        map.insert(3, "c");
        assert_eq!(map.len(), 3);
        map.clear();
        assert!(map.is_empty());
        // The map is reusable after a clear.
        map.insert(4, "d");
        assert_eq!(map.get(&4), Some("d"));
    }

    #[test]
    fn cap_hit_evicts_oldest_live_entry() {
        let map = TtlMap::<u32, u32>::new(ttl(), 2);
        map.insert(1, 10);
        map.insert(2, 20);
        // Now at the cap. A third insert must evict the oldest
        // live entry (key 1, the first insert).
        assert_eq!(map.insert(3, 30), InsertOutcome::EvictedOldest);
        assert_eq!(map.len(), 2);
        assert!(map.get(&1).is_none(), "oldest entry must be evicted");
        assert_eq!(map.get(&2), Some(20));
        assert_eq!(map.get(&3), Some(30));
    }

    #[test]
    fn insert_evicts_expired_opportunistically() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        map.insert(1, 10);
        std::thread::sleep(Duration::from_millis(80));
        // Entry 1 is dead; the opportunistic sweep on insert must
        // drop it before the new entry is added.
        assert_eq!(
            map.insert(2, 20),
            InsertOutcome::EvictedExpired,
            "opportunistic sweep must report expired evictions"
        );
        assert_eq!(map.len(), 1);
        assert!(map.get(&1).is_none());
        assert_eq!(map.get(&2), Some(20));
    }

    #[test]
    fn empty_map_reports_empty() {
        let map = TtlMap::<u32, u32>::new(ttl(), 8);
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
    }

    #[test]
    #[should_panic(expected = "max_entries > 0")]
    fn zero_cap_is_rejected() {
        let _ = TtlMap::<u32, u32>::new(ttl(), 0);
    }

    #[test]
    fn debug_includes_max_entries_and_ttl() {
        let map = TtlMap::<u32, u32>::new(ttl(), 4);
        let s = format!("{map:?}");
        assert!(s.contains("TtlMap"));
        assert!(s.contains("max_entries"));
        assert!(s.contains("ttl"));
    }

    #[test]
    fn concurrent_inserts_do_not_panic() {
        // Sanity check that the cache-backed map holds up under
        // concurrent inserts from many threads. We only assert the
        // post-condition (len <= max_entries, all keys present) — the
        // stress is whether the cap is honoured.
        use std::sync::Arc;
        use std::thread;

        let map = Arc::new(TtlMap::<u64, u64>::new(Duration::from_secs(60), 64));
        let mut handles = Vec::new();
        for t in 0..8 {
            let m = Arc::clone(&map);
            handles.push(thread::spawn(move || {
                for i in 0..32u64 {
                    m.insert(t * 1_000 + i, i);
                }
            }));
        }
        for h in handles {
            h.join().expect("thread join");
        }
        assert!(map.len() <= 64, "cap must be honoured under contention");
    }
}
