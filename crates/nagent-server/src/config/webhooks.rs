//! `webhooks` — `[webhooks]` section: the inbound webhook receiver
//! `POST /api/webhooks/:source` (plan 1796658886857 Axis 3 §3.4 item 1,
//! P1-3; migration 0024).
//!
//! The endpoint is public (no session auth — the provider signature is
//! the credential), so it carries its own guardrails: HMAC verification
//! of the raw body, a body cap, and a per-IP rate limit
//! (`[server.rate_limits].webhooks_per_min`). Processing is
//! enqueue-only: a verified delivery is persisted as a `pending`
//! `webhook_events` row and answered `202`.
//!
//! `enabled` is the master switch. The config is always parsed (no
//! cargo feature gate) so a build always surfaces typos at boot. The
//! route is only mounted when the auth DB is reachable too — mapping a
//! webhook repo to its owning user reads the per-user vault, which
//! only exists with auth on.
//!
//! The GitHub HMAC secret is operator-level
//! (`WEBHOOKS_GITHUB_SECRET` / `[webhooks].github_secret`): it is the
//! secret configured on the GitHub App / repo webhook, never a user
//! credential. It is never logged, never formatted into an error, and
//! never written to an audit row (AGENTS.md §6).

use crate::config::file::TomlWebhooksConfig;
use crate::config::{ConfigError, env_opt, resolve_opt_string, resolve_primitive};

#[derive(Clone)]
pub struct WebhooksConfig {
    /// Master switch for `POST /api/webhooks/:source`.
    pub enabled: bool,
    /// Hard cap on the raw request body (GitHub's own cap is 25 MiB;
    /// 1 MiB is ample for the event payloads we parse).
    pub max_body_bytes: usize,
    /// HMAC secret shared with the GitHub webhook (`X-Hub-Signature-256`).
    /// `None` = fail closed: the GitHub source answers 503.
    pub github_secret: Option<String>,
    /// Master switch for the drain supervisor + the `/api/webhook-bindings`
    /// routes (plan 1797490828000, P1-4). Defaults to `true`; the drain
    /// only runs when the blueprints subsystem is on too (a binding runs
    /// a task). When `false`, pending rows accumulate but are never
    /// drained and the binding routes are unmounted.
    pub drain_enabled: bool,
    /// Drain supervisor tick period (seconds).
    pub drain_tick_secs: u64,
    /// Max `pending` rows claimed per drain tick (bounds one tick's
    /// spawn burst; the rest stay `pending` for the next tick).
    pub drain_batch: i64,
    /// Concurrent drain run slots (separate from the interactive
    /// `run_slots` and the scheduler's background slots). Exhaustion
    /// leaves rows `pending` (backpressure, not loss).
    pub drain_run_slots: usize,
    /// A `processing` row older than this many seconds is failed
    /// (`drain crashed`) — fail-closed crash recovery, never re-run.
    pub drain_stale_secs: i64,
    /// A `pending` row older than this many hours is failed
    /// (`stale event`) — cost guard: every drained event is one LLM
    /// run, so a day-old backlog must not trickle into the model.
    pub drain_max_age_hours: i64,
    /// Per-user webhook binding cap.
    pub max_bindings_per_user: i64,
}

// Manual Debug so the shared secret can never land in a log line
// through a derived impl (AGENTS.md §6).
impl std::fmt::Debug for WebhooksConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhooksConfig")
            .field("enabled", &self.enabled)
            .field("max_body_bytes", &self.max_body_bytes)
            .field(
                "github_secret",
                &self.github_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("drain_enabled", &self.drain_enabled)
            .field("drain_tick_secs", &self.drain_tick_secs)
            .field("drain_batch", &self.drain_batch)
            .field("drain_run_slots", &self.drain_run_slots)
            .field("drain_stale_secs", &self.drain_stale_secs)
            .field("drain_max_age_hours", &self.drain_max_age_hours)
            .field("max_bindings_per_user", &self.max_bindings_per_user)
            .finish()
    }
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_body_bytes: 1024 * 1024,
            github_secret: None,
            drain_enabled: true,
            drain_tick_secs: 15,
            drain_batch: 10,
            drain_run_slots: 1,
            drain_stale_secs: 300,
            drain_max_age_hours: 24,
            max_bindings_per_user: 20,
        }
    }
}

impl WebhooksConfig {
    pub fn from_env_with_toml(toml: Option<&TomlWebhooksConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("WEBHOOKS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "WEBHOOKS_ENABLED",
            )?,
            max_body_bytes: resolve_primitive(
                env_opt("WEBHOOKS_MAX_BODY_BYTES").as_deref(),
                toml.max_body_bytes,
                defaults.max_body_bytes,
                "WEBHOOKS_MAX_BODY_BYTES",
            )?,
            github_secret: resolve_opt_string(
                env_opt("WEBHOOKS_GITHUB_SECRET").as_deref(),
                toml.github_secret.as_deref(),
            ),
            drain_enabled: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_ENABLED").as_deref(),
                toml.drain_enabled,
                defaults.drain_enabled,
                "WEBHOOKS_DRAIN_ENABLED",
            )?,
            drain_tick_secs: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_TICK_SECS").as_deref(),
                toml.drain_tick_secs,
                defaults.drain_tick_secs,
                "WEBHOOKS_DRAIN_TICK_SECS",
            )?,
            drain_batch: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_BATCH").as_deref(),
                toml.drain_batch,
                defaults.drain_batch,
                "WEBHOOKS_DRAIN_BATCH",
            )?,
            drain_run_slots: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_RUN_SLOTS").as_deref(),
                toml.drain_run_slots,
                defaults.drain_run_slots,
                "WEBHOOKS_DRAIN_RUN_SLOTS",
            )?,
            drain_stale_secs: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_STALE_SECS").as_deref(),
                toml.drain_stale_secs,
                defaults.drain_stale_secs,
                "WEBHOOKS_DRAIN_STALE_SECS",
            )?,
            drain_max_age_hours: resolve_primitive(
                env_opt("WEBHOOKS_DRAIN_MAX_AGE_HOURS").as_deref(),
                toml.drain_max_age_hours,
                defaults.drain_max_age_hours,
                "WEBHOOKS_DRAIN_MAX_AGE_HOURS",
            )?,
            max_bindings_per_user: resolve_primitive(
                env_opt("WEBHOOKS_MAX_BINDINGS_PER_USER").as_deref(),
                toml.max_bindings_per_user,
                defaults.max_bindings_per_user,
                "WEBHOOKS_MAX_BINDINGS_PER_USER",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fail_closed_on_secret() {
        let cfg = WebhooksConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_body_bytes, 1024 * 1024);
        assert!(cfg.github_secret.is_none());
    }

    #[test]
    fn drain_defaults_match_plan() {
        let cfg = WebhooksConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.drain_enabled);
        assert_eq!(cfg.drain_tick_secs, 15);
        assert_eq!(cfg.drain_batch, 10);
        assert_eq!(cfg.drain_run_slots, 1);
        assert_eq!(cfg.drain_stale_secs, 300);
        assert_eq!(cfg.drain_max_age_hours, 24);
        assert_eq!(cfg.max_bindings_per_user, 20);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlWebhooksConfig {
            max_body_bytes: Some(4096),
            github_secret: Some("toml-secret".into()),
            drain_batch: Some(25),
            ..Default::default()
        };
        let cfg = WebhooksConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.max_body_bytes, 4096);
        assert_eq!(cfg.drain_batch, 25);
        assert_eq!(cfg.drain_tick_secs, 15);
        assert!(cfg.enabled);
    }
}
