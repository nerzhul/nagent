//! `outbound_webhooks` — `[outbound_webhooks]` section: the per-user
//! outbound delivery targets (X13).
//!
//! The inbound receiver (`[webhooks]`) answers `POST
//! /api/webhooks/{source}`; this section configures the OUTGOING side:
//! when a run finishes, the dispatcher fans the event out to the
//! caller's enabled targets (Slack, Discord, ntfy, …) through the
//! shared egress client — SSRF pre-flight, host allowlist, timeout and
//! the AR1 circuit breaker all come from there.
//!
//! Fail-closed posture:
//!
//! - `enabled` is the master switch (default `false` — opt-in). With
//!   it off no dispatcher is built and the `/api/outbound-webhooks`
//!   routes stay unmounted.
//! - `allowlist` empty means NO delivery at all: the dispatcher refuses
//!   to fan out until the operator names the hosts deliveries may go
//!   to. Even with a non-empty allowlist, public IPs stay blocked
//!   unless the hostname is listed (the egress client skips its IP
//!   pre-resolution check only for allowlisted hosts).

use crate::config::file::TomlOutboundWebhooksConfig;
use crate::config::{ConfigError, env_opt, resolve_csv, resolve_primitive};

#[derive(Debug, Clone)]
pub struct OutboundWebhooksConfig {
    /// Master switch. Default: `false` (opt-in).
    pub enabled: bool,
    /// Max targets per user (the create route's cap check).
    pub max_targets_per_user: i64,
    /// Per-delivery request timeout (seconds).
    pub timeout_secs: u64,
    /// Max response body bytes read per delivery (discarded after the
    /// cap; the delivery only needs the status).
    pub max_response_bytes: usize,
    /// Retry count on delivery failure (bounded; the retry waits
    /// `retry_backoff_ms` first).
    pub max_retries: u32,
    /// Retry backoff (milliseconds).
    pub retry_backoff_ms: u64,
    /// Host allowlist for outbound deliveries (SSRF guard). Empty =
    /// deny all (fail-closed): the dispatcher delivers nothing until
    /// the operator names hosts. Entries follow the egress-client
    /// syntax: exact host, `*.suffix` glob, or bare `*` (tests only).
    pub allowlist: Vec<String>,
}

impl Default for OutboundWebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_targets_per_user: 10,
            timeout_secs: 10,
            max_response_bytes: 4096,
            max_retries: 1,
            retry_backoff_ms: 5000,
            allowlist: vec![],
        }
    }
}

impl OutboundWebhooksConfig {
    pub fn from_env_with_toml(
        toml: Option<&TomlOutboundWebhooksConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "OUTBOUND_WEBHOOKS_ENABLED",
            )?,
            max_targets_per_user: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_MAX_TARGETS_PER_USER").as_deref(),
                toml.max_targets_per_user,
                defaults.max_targets_per_user,
                "OUTBOUND_WEBHOOKS_MAX_TARGETS_PER_USER",
            )?,
            timeout_secs: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_TIMEOUT_SECS").as_deref(),
                toml.timeout_secs,
                defaults.timeout_secs,
                "OUTBOUND_WEBHOOKS_TIMEOUT_SECS",
            )?,
            max_response_bytes: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_MAX_RESPONSE_BYTES").as_deref(),
                toml.max_response_bytes,
                defaults.max_response_bytes,
                "OUTBOUND_WEBHOOKS_MAX_RESPONSE_BYTES",
            )?,
            max_retries: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_MAX_RETRIES").as_deref(),
                toml.max_retries,
                defaults.max_retries,
                "OUTBOUND_WEBHOOKS_MAX_RETRIES",
            )?,
            retry_backoff_ms: resolve_primitive(
                env_opt("OUTBOUND_WEBHOOKS_RETRY_BACKOFF_MS").as_deref(),
                toml.retry_backoff_ms,
                defaults.retry_backoff_ms,
                "OUTBOUND_WEBHOOKS_RETRY_BACKOFF_MS",
            )?,
            allowlist: resolve_csv(
                env_opt("OUTBOUND_WEBHOOKS_ALLOWLIST").as_deref(),
                toml.allowlist,
                defaults.allowlist,
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fail_closed() {
        let cfg = OutboundWebhooksConfig::from_env_with_toml(None).unwrap();
        assert!(!cfg.enabled, "opt-in master switch");
        assert_eq!(cfg.max_targets_per_user, 10);
        assert_eq!(cfg.timeout_secs, 10);
        assert_eq!(cfg.max_response_bytes, 4096);
        assert_eq!(cfg.max_retries, 1);
        assert_eq!(cfg.retry_backoff_ms, 5000);
        assert!(
            cfg.allowlist.is_empty(),
            "empty allowlist = deny all deliveries"
        );
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        // The env chain is exercised through the pure helpers in
        // `config::mod` tests (process-global env is not stubbable);
        // this test pins the TOML overlay + merge semantics.
        let toml = TomlOutboundWebhooksConfig {
            enabled: Some(true),
            timeout_secs: Some(30),
            allowlist: Some(vec!["webhook.site".into(), "*.example.com".into()]),
            ..Default::default()
        };
        let cfg = OutboundWebhooksConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.timeout_secs, 30);
        assert_eq!(cfg.allowlist, vec!["webhook.site", "*.example.com"]);
        // untouched knobs keep their defaults
        assert_eq!(cfg.max_targets_per_user, 10);
        assert_eq!(cfg.max_response_bytes, 4096);
    }
}
