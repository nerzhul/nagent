//! `ratelimit` — per-IP rate-limit knobs (`[server.rate_limits]`).
//!
//! Only the LLM proxy bucket lives here now — the STT bucket moved to
//! `nagent-voice-service` with the voice split (plan 1791998742957).
//!
//! See [`crate::rate_limit`] for the implementation.

use crate::config::file::TomlRateLimitConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

/// Rate-limit knobs applied per source IP.
#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    /// Maximum LLM HTTP requests per source IP per minute. Applied
    /// to `/v1/chat/completions` and `/v1/models`.
    pub llm_per_min: u32,
    /// Maximum inbound webhook deliveries per source IP per minute.
    /// Applied to `POST /api/webhooks/:source` (plan 1796658886857
    /// Axis 3 §3.4 item 1).
    pub webhooks_per_min: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            llm_per_min: 30,
            webhooks_per_min: 60,
        }
    }
}

impl RateLimitConfig {
    pub fn from_env_with_toml(toml: Option<&TomlRateLimitConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            llm_per_min: resolve_primitive(
                env_opt("LLM_RATE_PER_MIN").as_deref(),
                toml.llm_per_min,
                defaults.llm_per_min,
                "LLM_RATE_PER_MIN",
            )?,
            webhooks_per_min: resolve_primitive(
                env_opt("WEBHOOKS_RATE_PER_MIN").as_deref(),
                toml.webhooks_per_min,
                defaults.webhooks_per_min,
                "WEBHOOKS_RATE_PER_MIN",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_default_matches_plan() {
        // We test the `Default` impl directly rather than round-tripping
        // through `from_env()`: mutating process-global env vars from
        // unit tests is racy under `cargo test`'s parallel harness. The
        // env-var wiring is covered end-to-end by the `rate_limit`
        // integration tests' `start_test_server_with` helper.
        let cfg = RateLimitConfig::default();
        assert_eq!(cfg.llm_per_min, 30, "LLM_RATE_PER_MIN default should be 30");
        assert_eq!(
            cfg.webhooks_per_min, 60,
            "WEBHOOKS_RATE_PER_MIN default should be 60"
        );
    }
}
