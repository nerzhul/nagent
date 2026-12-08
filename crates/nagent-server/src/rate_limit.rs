//! Per-source-IP rate limiting.
//!
//! One bucket per remote `IpAddr`, refilling at `tokens_per_minute /
//! 60` cells per second up to a capacity of `tokens_per_minute` cells.
//! The bucket math is delegated to `governor` (GCRA) through
//! [`nagent_support::ratelimit::BucketMap`] (crate-swap catalogue
//! item 1); [`RateLimiter::check`] consumes one cell and returns
//! [`RateLimitError::Limited`] if the bucket is empty.
//!
//! ## Loopback bypass
//!
//! Loopback addresses (`127.0.0.0/8` and `::1`) bypass the bucket
//! entirely. This is deliberate: local development (and the test
//! suite) should not be throttled by the same envelope that protects
//! the LAN-facing surface. Operators that want to throttle loopback
//! too can remove the bypass in [`RateLimiter::check`] — there is no
//! configuration knob for it because the alternative (a "no bypass"
//! knob that defaults to off) is more error-prone than the current
//! hard-coded carve-out.
//!
//! ## Memory bound
//!
//! Buckets are kept for every IP the server has ever seen in this
//! process. To avoid unbounded growth, an idle eviction sweep runs on
//! every Nth `check()` call (configurable, default every 1024 calls)
//! and removes buckets whose state is indistinguishable from a fresh
//! key (i.e. fully refilled).
//!
//! ## Concurrency
//!
//! The governor state store is a `DashMap`, whose shards give
//! per-bucket contention; the only multi-shard write happens on the
//! eviction sweep, which is fine because it touches at most a handful
//! of buckets at a time.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use nagent_support::ratelimit::{BucketDecision, BucketMap};
use thiserror::Error;

/// Outcome of a single rate-limit check.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RateLimitError {
    /// The bucket is empty; the caller must reject the request with
    /// `429 Too Many Requests` (or close the WS with the same idea).
    #[error("rate limit exceeded for {ip}: retry after {retry_after_ms} ms")]
    Limited {
        ip: IpAddr,
        /// Suggested minimum delay before the next attempt is likely
        /// to succeed. Used to populate the `Retry-After` header on
        /// HTTP responses.
        retry_after_ms: u64,
    },
}

/// Configuration knob for [`RateLimiter`].
#[derive(Debug, Clone, Copy)]
pub struct RateLimitPolicy {
    /// Maximum number of cells the bucket can hold per minute, and
    /// the refill rate per minute. Capacity and rate are equal — a
    /// fully-drained bucket refills to full in exactly 60 s.
    pub tokens_per_minute: u32,
}

impl RateLimitPolicy {
    const fn new(tokens_per_minute: u32) -> Self {
        Self { tokens_per_minute }
    }
}

/// A per-IP rate limiter backed by a governor keyed bucket map.
///
/// Cheap to clone: the inner map is wrapped in an `Arc`, and a
/// `RateLimiter` instance is meant to live in the shared
/// [`crate::AppState`].
///
/// The per-cell math and the eviction sweep live in
/// [`nagent_support::ratelimit::BucketMap`] (crate-swap catalogue
/// item 1) so every limiter in the workspace (per-IP here and in
/// `nagent-voice-service`, the login families in
/// [`crate::auth::login_rate_limit`]) shares the same engine. This
/// struct only layers the loopback bypass and the per-IP keying on
/// top.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<RateLimiterInner>,
}

struct RateLimiterInner {
    policy: RateLimitPolicy,
    /// Buckets keyed by source IP. The shared `BucketMap` owns the
    /// per-cell math + sweep; this module only layers the loopback
    /// bypass and the per-IP keying on top.
    buckets: BucketMap<IpAddr>,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("policy", &self.inner.policy)
            .field("buckets", &self.inner.buckets.len())
            .finish()
    }
}

impl RateLimiter {
    /// Construct a new limiter with the given per-minute budget.
    pub fn new(policy: RateLimitPolicy) -> Self {
        Self {
            inner: Arc::new(RateLimiterInner {
                policy,
                buckets: BucketMap::new(policy.tokens_per_minute, Duration::from_secs(60)),
            }),
        }
    }

    /// Try to consume one cell for `ip`.
    ///
    /// - Loopback addresses bypass the bucket entirely — the carve-out
    ///   is hard-coded (see the module doc: no configuration knob).
    /// - On success returns `Ok(())`.
    /// - On rejection returns [`RateLimitError::Limited`] with a
    ///   `retry_after_ms` hint based on the time required to refill a
    ///   single cell at the configured rate.
    pub fn check(&self, ip: IpAddr) -> Result<(), RateLimitError> {
        // The resolver runs *after* this check, so a caller that
        // pre-resolves the IP via `resolve_client_ip` will see
        // loopback as `127.0.0.1` and skip the bucket.
        if is_loopback(ip) {
            return Ok(());
        }

        if self.inner.buckets.should_sweep() {
            self.sweep_idle_buckets_inner();
        }

        match self.inner.buckets.check(&ip) {
            BucketDecision::Allow => Ok(()),
            BucketDecision::Deny { retry_after } => {
                let retry_after_ms = retry_after.as_millis().min(u64::MAX as u128) as u64;
                Err(RateLimitError::Limited { ip, retry_after_ms })
            }
        }
    }

    /// Convenience wrapper for callers that may or may not have a
    /// peer IP. `None` always succeeds; this is the path used by
    /// per-frame WS checks when the connection was opened without
    /// `ConnectInfo` (test harness, in-process pipelines).
    pub fn check_opt(&self, ip: Option<IpAddr>) -> Result<(), RateLimitError> {
        match ip {
            Some(ip) => self.check(ip),
            None => Ok(()),
        }
    }

    /// Returns the configured `tokens_per_minute` budget. Useful for
    /// the `/api/version`-style introspection we may add later; right
    /// now it exists for the test suite.
    pub fn tokens_per_minute(&self) -> u32 {
        self.inner.policy.tokens_per_minute
    }

    /// Trigger the eviction sweep deterministically (test-only entry
    /// point). Production code drives the sweep indirectly through
    /// the shared
    /// [`nagent_support::ratelimit::SweepClock`].
    #[doc(hidden)]
    pub fn sweep_idle_buckets(&self) {
        self.sweep_idle_buckets_inner();
    }

    fn sweep_idle_buckets_inner(&self) {
        let _ = self.inner.buckets.sweep();
    }
}

/// Loopback predicate.
///
/// IPv4 loopback is `127.0.0.0/8` (any address starting with `127.`).
/// IPv6 loopback is `::1`. Anything else is treated as a remote
/// address and subject to the bucket.
fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Resolve the source IP for a request, honouring
/// `X-Forwarded-For` only when the TCP peer is in the
/// `TrustedProxiesConfig::cidrs` list (security plan #5).
///
/// Behaviour matrix:
///
/// | Peer in trusted CIDRs? | `X-Forwarded-For` present? | Returned IP        |
/// |------------------------|----------------------------|--------------------|
/// | yes                    | yes                        | leftmost XFF entry  |
/// | yes                    | no                         | peer IP            |
/// | no                     | yes                        | peer IP (XFF ignored — public client must not be able to spoof its bucket) |
/// | no                     | no                         | peer IP            |
///
/// The function does NOT consult `loopback_bypass` — that is the
/// caller's decision once the IP has been resolved. Returning
/// the peer IP for untrusted peers means a forged
/// `X-Forwarded-For` from the public internet can never move a
/// request into a different bucket.
pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer: IpAddr,
    trusted: &crate::config::TrustedProxiesConfig,
) -> IpAddr {
    if !trusted.is_trusted(peer) {
        return peer;
    }
    // Peer is trusted — honour `X-Forwarded-For`.
    let Some(raw) = headers.get("x-forwarded-for") else {
        return peer;
    };
    let Ok(s) = raw.to_str() else { return peer };
    // Leftmost entry is the original client per RFC 7239 / common
    // proxy conventions; subsequent entries are the proxy chain.
    // We trust the proxy to have set these correctly because we
    // already verified the peer is in our trusted CIDR list.
    let first = s.split(',').next().unwrap_or("").trim();
    if let Ok(parsed) = first.parse::<IpAddr>() {
        return parsed;
    }
    peer
}

/// Shared limiter for the LLM proxy.
pub type LlmRateLimiter = RateLimiter;

impl RateLimitPolicy {
    /// Build an LLM proxy policy from the configured `llm_per_min`.
    pub fn llm(per_min: u32) -> Self {
        Self::new(per_min)
    }

    /// Build an inbound-webhook policy from the configured
    /// `webhooks_per_min` (plan 1796658886857 Axis 3 §3.4 item 1).
    pub fn webhooks(per_min: u32) -> Self {
        Self::new(per_min)
    }
}

/// Helper used by tests / callers that hold a `SocketAddr` and want to
/// extract the IP half.
pub fn ip_from_socket(addr: std::net::SocketAddr) -> IpAddr {
    addr.ip()
}

#[allow(dead_code)]
const LOOPBACK_V4_EXAMPLE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    fn remote_v4() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)) // TEST-NET-3
    }
    fn remote_v4_other() -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 8))
    }
    fn remote_v6() -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1))
    }

    #[test]
    fn loopback_ips_always_pass() {
        let rl = RateLimiter::new(RateLimitPolicy::new(1));
        let v4_loop = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v6_loop = IpAddr::V6(Ipv6Addr::LOCALHOST);
        // Even at 1 cell/min we should never see a Limited error.
        for _ in 0..100 {
            assert!(rl.check(v4_loop).is_ok());
            assert!(rl.check(v6_loop).is_ok());
        }
        assert!(
            rl.inner.buckets.is_empty(),
            "loopback must not create buckets"
        );
    }

    #[test]
    fn bucket_is_independent_per_ip() {
        let rl = RateLimiter::new(RateLimitPolicy::new(2));
        // Drain the bucket for IP A.
        assert!(rl.check(remote_v4()).is_ok());
        assert!(rl.check(remote_v4()).is_ok());
        // Next call must be rejected.
        let err = rl.check(remote_v4()).unwrap_err();
        assert!(matches!(err, RateLimitError::Limited { .. }));
        // IP B is independent.
        assert!(rl.check(remote_v4_other()).is_ok());
    }

    #[test]
    fn rejected_call_reports_retry_after() {
        // 60 cells/min → 1 cell per second.
        let rl = RateLimiter::new(RateLimitPolicy::new(60));
        // Drain.
        for _ in 0..60 {
            assert!(rl.check(remote_v4()).is_ok());
        }
        let err = rl.check(remote_v4()).unwrap_err();
        match err {
            RateLimitError::Limited { retry_after_ms, .. } => {
                // Should ask for a wait in the order of one cell's
                // worth (1 s), not zero and not forever.
                assert!(
                    (500..=1500).contains(&retry_after_ms),
                    "retry_after_ms out of expected band: {retry_after_ms}"
                );
            }
        }
    }

    #[test]
    fn refill_restores_capacity() {
        // 6 000 cells/min → 100 cells/s → 10 ms per cell.
        let rl = RateLimiter::new(RateLimitPolicy::new(6_000));
        // Drain.
        for _ in 0..3 {
            assert!(rl.check(remote_v4()).is_ok());
        }
        // Sleep enough for at least one new cell.
        std::thread::sleep(Duration::from_millis(30));
        assert!(rl.check(remote_v4()).is_ok());
    }

    #[test]
    fn zero_budget_never_admits() {
        let rl = RateLimiter::new(RateLimitPolicy::new(0));
        let err = rl.check(remote_v4()).unwrap_err();
        assert!(matches!(err, RateLimitError::Limited { .. }));
    }

    #[test]
    fn v6_remote_uses_its_own_bucket() {
        let rl = RateLimiter::new(RateLimitPolicy::new(1));
        assert!(rl.check(remote_v4()).is_ok());
        assert!(rl.check(remote_v4()).is_err());
        // Different family → different bucket.
        assert!(rl.check(remote_v6()).is_ok());
    }

    #[test]
    fn sweep_keeps_recent_buckets_and_drops_refilled_ones() {
        // A huge per-minute budget makes the replenish interval tiny
        // (10 µs/cell), so a bucket is fully refilled — and evictable —
        // almost immediately.
        let rl = RateLimiter::new(RateLimitPolicy::new(6_000_000));
        assert!(rl.check(remote_v4()).is_ok());
        assert_eq!(rl.inner.buckets.len(), 1);
        // Just used: the sweep must not drop it.
        rl.sweep_idle_buckets();
        assert_eq!(
            rl.inner.buckets.len(),
            1,
            "recently used bucket must survive the sweep"
        );
        std::thread::sleep(Duration::from_millis(5));
        rl.sweep_idle_buckets();
        assert!(
            rl.inner.buckets.is_empty(),
            "fully refilled idle buckets should be evicted"
        );
    }

    // ---- security plan #5: trusted-proxies / X-Forwarded-For -------------

    fn trusted_with(cidrs: &[&str]) -> crate::config::TrustedProxiesConfig {
        let out = crate::config::TrustedProxiesConfig {
            cidrs: cidrs
                .iter()
                .map(|c| c.parse::<ipnet::IpNet>().expect("valid CIDR"))
                .collect(),
            loopback_bypass: true,
        };
        // Validate via the helper so any test break is loud.
        for cidr in cidrs {
            assert!(
                out.is_trusted(cidr.split('/').next().unwrap().parse().unwrap()),
                "CIDR {cidr} should be in its own trust list"
            );
        }
        out
    }

    #[test]
    fn xff_ignored_when_peer_is_not_trusted() {
        // Public client cannot spoof their bucket key.
        let trusted = trusted_with(&["10.0.0.0/8"]);
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        // Peer is 198.51.100.5 (a public IP outside the trusted CIDR).
        let resolved = resolve_client_ip(&h, "198.51.100.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "198.51.100.5".parse::<IpAddr>().unwrap(),
            "XFF from an untrusted peer must be ignored"
        );
    }

    #[test]
    fn xff_used_when_peer_is_trusted() {
        // Reverse-proxy peer in the trusted CIDR — XFF is honoured
        // so the real client ends up in their own bucket.
        let trusted = trusted_with(&["10.0.0.0/8"]);
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let resolved = resolve_client_ip(&h, "10.0.0.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "203.0.113.7".parse::<IpAddr>().unwrap(),
            "XFF must be honoured from a trusted proxy peer"
        );
    }

    #[test]
    fn xff_leftmost_is_used() {
        // Common reverse-proxy convention: XFF is `client, proxy1,
        // proxy2`. The leftmost is the original client.
        let trusted = trusted_with(&["10.0.0.0/8"]);
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            "203.0.113.7, 198.51.100.1, 10.0.0.5".parse().unwrap(),
        );
        let resolved = resolve_client_ip(&h, "10.0.0.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "203.0.113.7".parse::<IpAddr>().unwrap(),
            "leftmost XFF entry must win"
        );
    }

    #[test]
    fn xff_missing_falls_back_to_peer() {
        let trusted = trusted_with(&["10.0.0.0/8"]);
        let h = HeaderMap::new();
        let resolved = resolve_client_ip(&h, "10.0.0.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "10.0.0.5".parse::<IpAddr>().unwrap(),
            "no XFF + trusted peer = peer IP"
        );
    }

    #[test]
    fn xff_malformed_falls_back_to_peer() {
        let trusted = trusted_with(&["10.0.0.0/8"]);
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        let resolved = resolve_client_ip(&h, "10.0.0.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "10.0.0.5".parse::<IpAddr>().unwrap(),
            "a malformed XFF entry must not poison the bucket key"
        );
    }

    #[test]
    fn xff_empty_cidr_means_no_proxies_trusted() {
        let trusted = trusted_with(&[]);
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let resolved = resolve_client_ip(&h, "10.0.0.5".parse().unwrap(), &trusted);
        assert_eq!(
            resolved,
            "10.0.0.5".parse::<IpAddr>().unwrap(),
            "empty CIDR list = no proxy is trusted, XFF is ignored"
        );
    }
}
