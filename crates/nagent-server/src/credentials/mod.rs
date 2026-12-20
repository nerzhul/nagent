//! Per-user credentials framework.
//!
//! Lets the chat agent subsystem store, retrieve, and audit
//! hostname/login/password tuples per (user, service, field). Plaintext
//! values are never logged or persisted in clear; ciphertext lives in
//! `user_credentials`, encryption happens through [`aes_gcm`] with a
//! server-side key loaded from `[auth.credentials].key` at boot.
//!
//! Module layout:
//! - [`key`]: `CredentialsKey` — zeroized `Secret<[u8; 32]>` parsed from
//!   a hex env var.
//! - [`crypto`]: `seal`/`open` thin wrappers around `aes-gcm`.
//! - [`resolver`]: `CredentialResolver` — async reader that decrypts
//!   on demand and writes one audit row per call. The per-request
//!   plaintext cache used to live here but moved to
//!   `nagent_agents::credential_cache` so it can
//!   share the `TtlMap` infrastructure every other per-user map
//!   uses.
//! - [`routes`]: HTTP handlers for the `/api/integrations*` family.
//!
//! The trait evolution lives in [`crate::agents`]: every agent takes
//! `&UserContext` as its first argument and resolves secrets via
//! `ctx.secret("svc", "field")`.

pub mod crypto;
pub mod key;
pub mod resolver;
pub mod routes;

#[cfg(feature = "caldav-agent")]
pub mod caldav_probe;

#[cfg(feature = "email-agent")]
pub mod email_probe;

#[cfg(feature = "github-agent")]
pub mod github_accounts;

#[cfg(feature = "github-agent")]
pub mod github_api;

#[cfg(feature = "github-agent")]
pub mod github_probe;

#[cfg(feature = "github-agent")]
pub mod github_probe_repo;

#[cfg(feature = "metrics-agent")]
pub mod metrics_endpoints;

#[cfg(feature = "shortcut-api")]
pub mod shortcut_api;

#[cfg(feature = "shortcut-api")]
pub mod shortcut_probe;

pub use crypto::{EncryptedSecret, decrypt, decrypt_row, encrypt};
pub use key::{CredentialsKey, CredentialsKeyError};
pub use resolver::{CredentialError, CredentialResolver, read_decrypted_field};

/// One `info`-level timing row per pure-API dashboard call, emitted on
/// drop so every return path of a handler is covered. Used by the
/// `github_api` / `shortcut_api` dashboard endpoints to make the list
/// latency measurable in production logs (`call` + `elapsed_ms`);
/// the finer per-repo cache hit/miss and aggregation summaries are
/// logged inside the `nagent-github` / `nagent-shortcut` clients.
#[cfg(any(feature = "github-agent", feature = "shortcut-api"))]
pub(crate) mod api_timing {
    pub(crate) struct ApiCallTimer {
        call: &'static str,
        user_id: uuid::Uuid,
        t0: std::time::Instant,
    }

    impl ApiCallTimer {
        pub(crate) fn start(call: &'static str, user_id: uuid::Uuid) -> Self {
            Self {
                call,
                user_id,
                t0: std::time::Instant::now(),
            }
        }
    }

    impl Drop for ApiCallTimer {
        fn drop(&mut self) {
            tracing::info!(
                user_id = %self.user_id,
                call = self.call,
                elapsed_ms = self.t0.elapsed().as_millis() as u64,
                "integrations api call"
            );
        }
    }
}
