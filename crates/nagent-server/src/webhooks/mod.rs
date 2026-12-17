//! `webhooks` — inbound webhook receiver `POST /api/webhooks/:source`
//! (plan 1796658886857 Axis 3 §3.4 item 1, P1-3; migration 0024).
//!
//! The endpoint is public — the provider's HMAC signature is the
//! credential, not a nagent session — so it lives in the public
//! subtree with its own guardrails (all fail-closed):
//!
//! - body cap: `[webhooks].max_body_bytes` (inner `DefaultBodyLimit`;
//!   the public subtree has no outer cap);
//! - per-IP rate limit: `[server.rate_limits].webhooks_per_min`
//!   (`WEBHOOKS_RATE_PER_MIN`), keyed on the resolved client IP
//!   (`X-Forwarded-For` only from trusted proxies);
//! - HMAC-SHA256 verification of the raw body against the operator
//!   secret (`X-Hub-Signature-256` for GitHub) — see [`verify`];
//! - enqueue-only processing with delivery-id dedupe: a verified
//!   delivery becomes one `pending` row in `webhook_events`
//!   (`UNIQUE(source, delivery_id)`), and the handler answers `202`.
//!   Draining pending rows into headless runs
//!   (`blueprint_runs.source = 'webhook'`, migration 0023) is a later
//!   phase; v1 only accepts + persists.
//!
//! The repo in the payload is mapped to its owning user through the
//! per-user vault (`github.dashboard_repos`), which is why the state
//! — and therefore the mounted route — requires the auth DB: without
//! auth there is no user to attribute a delivery to, and the route
//! stays unmounted (404).
//!
//! Audit rows (`auth_events`, provider `webhooks`) carry kind / ip /
//! user-agent / resolved user only — never the signature, the secret,
//! or the payload (AGENTS.md §6).

pub mod bindings;
pub mod drain;
pub mod excerpt;
pub mod routes;
pub mod verify;

use crate::config::{RateLimitConfig, WebhooksConfig};
use crate::rate_limit::{RateLimitPolicy, RateLimiter};

/// Sub-state for the webhook receiver. `None` on `AppState` when
/// `[webhooks].enabled = false` or there is no auth DB.
#[derive(Clone)]
pub struct WebhooksState {
    pub store: nagent_db::Db,
    pub cfg: WebhooksConfig,
    pub limiter: RateLimiter,
}

impl std::fmt::Debug for WebhooksState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhooksState")
            .field("cfg", &self.cfg)
            .field("limiter", &self.limiter)
            .finish_non_exhaustive()
    }
}

/// Build the webhook state. Returns `None` when the subsystem is
/// disabled. The caller passes the auth DB only when auth is on, so
/// the route is never mounted without a way to attribute deliveries.
pub fn build_webhooks_state(
    cfg: &WebhooksConfig,
    store: nagent_db::Db,
    rate_limit: &RateLimitConfig,
) -> Option<WebhooksState> {
    if !cfg.enabled {
        return None;
    }
    Some(WebhooksState {
        store,
        cfg: cfg.clone(),
        limiter: RateLimiter::new(RateLimitPolicy::webhooks(rate_limit.webhooks_per_min)),
    })
}

// `WebhooksConfig` has a manual `Debug` impl that redacts
// `github_secret`, so this sub-state's Debug projection is safe to
// log (AGENTS.md §6).
