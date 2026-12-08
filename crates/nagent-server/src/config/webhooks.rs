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

/// Configuration for the inbound webhook receiver.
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
            .finish()
    }
}

impl Default for WebhooksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_body_bytes: 1024 * 1024,
            github_secret: None,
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
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlWebhooksConfig {
            max_body_bytes: Some(4096),
            github_secret: Some("toml-secret".into()),
            ..Default::default()
        };
        let cfg = WebhooksConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.max_body_bytes, 4096);
        assert_eq!(cfg.github_secret.as_deref(), Some("toml-secret"));
        assert!(cfg.enabled);
    }
}
