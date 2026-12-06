//! Per-source-IP token bucket for the voice service's STT traffic.
//!
//! Thin port of `nagent-server`'s `rate_limit` module: the bucket
//! math lives in [`nagent_support::ratelimit::TokenBucketMap`], this
//! module only layers the loopback bypass and the per-IP keying on
//! top (the voice service has no trusted-proxy concept — it is meant
//! to sit behind TLS-terminating ingress, and the JWT is the real
//! gate).

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nagent_support::ratelimit::TokenDecision;
use thiserror::Error;

/// Outcome of a single rate-limit check.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RateLimitError {
    #[error("rate limit exceeded for {ip}: retry after {retry_after_ms} ms")]
    Limited { ip: IpAddr, retry_after_ms: u64 },
}

/// Per-IP token-bucket rate limiter. Cheap to clone.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<RateLimiterInner>,
}

struct RateLimiterInner {
    tokens_per_minute: u32,
    buckets: nagent_support::ratelimit::TokenBucketMap<IpAddr>,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("tokens_per_minute", &self.inner.tokens_per_minute)
            .field("buckets", &self.inner.buckets.len())
            .finish()
    }
}

impl RateLimiter {
    pub fn new(tokens_per_minute: u32) -> Self {
        Self {
            inner: Arc::new(RateLimiterInner {
                tokens_per_minute,
                buckets: nagent_support::ratelimit::TokenBucketMap::new(),
            }),
        }
    }

    fn refill_per_ms(&self) -> f64 {
        if self.inner.tokens_per_minute == 0 {
            0.0
        } else {
            (self.inner.tokens_per_minute as f64) / 60_000.0
        }
    }

    /// Try to consume one token for `ip`. Loopback bypasses the
    /// bucket (dev workflow, same as the main server).
    pub fn check(&self, ip: IpAddr) -> Result<(), RateLimitError> {
        if is_loopback(ip) {
            return Ok(());
        }
        if self.inner.buckets.should_sweep() {
            let cap = self.inner.tokens_per_minute as f64;
            let _ = self
                .inner
                .buckets
                .sweep_idle(Instant::now(), Duration::from_secs(60), cap);
        }
        let cap = self.inner.tokens_per_minute as f64;
        let refill = self.refill_per_ms();
        match self
            .inner
            .buckets
            .try_consume(ip, cap, refill, Instant::now())
        {
            TokenDecision::Allow => Ok(()),
            TokenDecision::Deny { retry_after } => {
                let retry_after_ms = retry_after.as_millis().min(u64::MAX as u128) as u64;
                Err(RateLimitError::Limited { ip, retry_after_ms })
            }
        }
    }

    /// `None` always succeeds (in-process tests without a peer IP).
    pub fn check_opt(&self, ip: Option<IpAddr>) -> Result<(), RateLimitError> {
        match ip {
            Some(ip) => self.check(ip),
            None => Ok(()),
        }
    }
}

fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}
