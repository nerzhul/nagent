//! `limits` — `[server.limits]` section: HTTP transport guardrails
//! (plan S-1).
//!
//! See [`crate::http::build_router`] for the body / timeout layers
//! that consume these knobs.

use crate::config::file::TomlLimitsConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

/// Limits applied to the HTTP transport.
#[derive(Debug, Clone)]
pub struct LimitsConfig {
    /// Per-request timeout for non-streaming routes, in milliseconds.
    /// Applied through `tower_http::timeout::TimeoutLayer` to every
    /// `/api/*`, `/v1/agents/*`, `/v1/credentials*`, and `/v1/models`
    /// route. SSE (`/v1/chat/completions`) and WebSocket upgrades are
    /// exempt — the upstream LLM client already bounds
    /// `/v1/chat/completions` and the WS handshake is bounded
    /// by axum itself. Defaults to 30 s.
    pub request_timeout_ms: u64,
    /// Maximum size of a single HTTP request body, in bytes. Applied
    /// through `axum::extract::DefaultBodyLimit` to every `/v1/*` and
    /// `/api/*` route so axum rejects oversized uploads with
    /// `413 Payload Too Large` before they reach a handler. The
    /// default (2 MiB) mirrors axum's built-in limit, but is now an
    /// operator-tunable knob so `/v1/documents` (which needs a larger
    /// upload) and the LLM proxy (which needs smaller prompts) can
    /// diverge from the default.
    pub body_limit_bytes: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            request_timeout_ms: 30_000,
            body_limit_bytes: 2 * 1024 * 1024,
        }
    }
}

impl LimitsConfig {
    pub fn from_env_with_toml(toml: Option<&TomlLimitsConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            // Floor at 1 s so a misconfigured `0` does not make
            // every handler crash immediately; the floor is small
            // enough that no real-world call needs to take longer
            // than the operator can reasonably expect.
            request_timeout_ms: resolve_primitive(
                env_opt("REQUEST_TIMEOUT_MS").as_deref(),
                toml.request_timeout_ms,
                defaults.request_timeout_ms,
                "REQUEST_TIMEOUT_MS",
            )?
            .max(1_000),
            // Floor at 1 KiB so the knob cannot accidentally become 0
            // (which disables the body limit and re-opens the axum
            // default 2 MiB via a different code path).
            body_limit_bytes: resolve_primitive(
                env_opt("BODY_LIMIT_BYTES").as_deref(),
                toml.body_limit_bytes,
                defaults.body_limit_bytes,
                "BODY_LIMIT_BYTES",
            )?
            .max(1024),
        })
    }
}
