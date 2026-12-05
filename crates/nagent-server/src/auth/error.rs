//! Error types for the auth subsystem.
//!
//! All fallible auth operations return `Result<T, AuthError>`. The
//! axum handlers translate the variants into the appropriate HTTP
//! status code via the `IntoResponse` impl in [`crate::auth::routes`].

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// The supplied credentials did not match (wrong password,
    /// unknown email, expired challenge).
    #[error("invalid credentials")]
    InvalidCredentials,
    /// The caller is authenticated but not authorized for the
    /// requested action (e.g. registering a passkey on someone
    /// else's behalf when `self_registration = false`).
    #[error("forbidden")]
    Forbidden,
    /// The request violated a server-side invariant (e.g. csrf
    /// mismatch, missing header, malformed payload). Maps to 400.
    #[error("bad request: {0}")]
    BadRequest(String),
    /// The caller is unauthenticated. Maps to 401.
    #[error("unauthenticated")]
    Unauthenticated,
    /// The account has been administratively disabled.
    #[error("account disabled")]
    AccountDisabled,
    /// Rate limit tripped. Maps to 429 with a `Retry-After` header.
    #[error("rate limited; retry after {retry_after_secs}s")]
    RateLimited {
        /// Suggested minimum delay before the next attempt.
        retry_after_secs: u64,
    },
    /// The supplied value is already taken (duplicate email on
    /// registration). Maps to 409.
    #[error("conflict: {0}")]
    Conflict(String),
    /// The requested resource does not exist (or, for
    /// cross-user scoped deletes, the row belongs to another
    /// user and is therefore invisible to the caller). Maps to
    /// 404.
    #[error("not found")]
    NotFound,
    /// An upstream dependency failed (e.g. a configured LLM provider's
    /// `/v1/models` answered non-2xx). Maps to 502; the payload string
    /// is caller-safe by construction (status only, never credentials).
    #[error("upstream error: {0}")]
    BadGateway(String),
    /// Underlying database error.
    #[error("database error: {0}")]
    Database(nagent_db::Error),
    /// Cryptographic / hashing error (argon2, base64, etc.).
    /// Cryptographic / hashing error (argon2, base64, etc.).
    #[error("crypto error: {0}")]
    Crypto(String),
    /// Bounded blocking pool saturated (plan R1a): the queue is
    /// full or the wait timeout fired before Argon2 / PDF could
    /// acquire a permit. Maps to `503 Service Unavailable` with
    /// a `Retry-After` header so a burst cannot pile up
    /// unbounded.
    #[error("auth subsystem saturated; retry shortly")]
    Saturated,
    /// Internal misconfiguration — the operator-facing message
    /// says "server misconfigured" so secrets do not leak.
    #[error("internal: {0}")]
    Internal(String),
}

/// Helper for auth handlers: pull the auth store off an
/// `Arc<AppState>`. Refuses with `AuthError::Internal` if the
/// store is not configured — which would be a bug since the auth
/// subtree is only mounted when `auth.enabled = true` (which
/// `auto_bootstrap` enforces by populating `state.auth`).
pub fn require_auth_store(
    state: &std::sync::Arc<crate::AppState>,
) -> Result<&nagent_db::Db, AuthError> {
    state
        .auth
        .as_ref()
        .map(|a| &a.store)
        .ok_or_else(|| {
            AuthError::Internal(
                "auth_store is not configured; the auth subtree should not be mounted when auth is disabled".into(),
            )
        })
}

/// Helper for auth handlers that already extracted an
/// `AuthState` sub-state via `FromRef`. Same semantics as
/// [`require_auth_store`] but skips the `Option` unwrap because
/// the auth subtree is only mounted when `auth` is `Some`.
pub fn require_auth_store_from_auth(state: &crate::AuthState) -> Result<&nagent_db::Db, AuthError> {
    Ok(&state.store)
}

/// Helper for auth handlers that need the unscoped, cross-user
/// repositories ([`nagent_db::AdminDb`]). The auth subtree is the
/// place where lookups like `users.get_by_email` /
/// `passkeys.get_by_credential_id` legitimately need cross-user
/// reach — the layering guard (package E) tracks the call sites.
pub fn require_admin_store_from_auth(
    state: &crate::AuthState,
) -> Result<nagent_db::AdminDb, AuthError> {
    Ok(state.store.admin())
}

/// Helper for auth handlers: pull the passkey sub-state off an
/// `Arc<AppState>`. Returns `AuthError::Internal` when passkey is
/// not enabled — the passkey routes are only mounted when
/// `state.auth.passkey.is_some()`, so hitting this in a handler
/// indicates a wiring bug.
pub fn require_passkey_state(
    state: &std::sync::Arc<crate::AppState>,
) -> Result<&crate::auth::passkey::PasskeyState, AuthError> {
    state
        .auth
        .as_ref()
        .and_then(|a| a.passkey.as_ref())
        .ok_or_else(|| {
            AuthError::Internal(
                "passkey backend is not configured; the passkey routes should not be mounted when passkey is disabled".into(),
            )
        })
}

/// Helper for auth handlers: pull the passkey sub-state off an
/// `AuthState`. Same semantics as [`require_passkey_state`] but
/// assumes the caller already extracted the sub-state.
pub fn require_passkey_state_from_auth(
    state: &crate::AuthState,
) -> Result<&crate::auth::passkey::PasskeyState, AuthError> {
    state.passkey.as_ref().ok_or_else(|| {
        AuthError::Internal(
            "passkey backend is not configured; the passkey routes should not be mounted when passkey is disabled".into(),
        )
    })
}

/// Helper for auth handlers: pull the OIDC sub-state off an
/// `Arc<AppState>`. Returns `AuthError::Internal` when OIDC is
/// not enabled.
pub fn require_oidc_state(
    state: &std::sync::Arc<crate::AppState>,
) -> Result<&crate::auth::oidc::OidcState, AuthError> {
    state
        .auth
        .as_ref()
        .and_then(|a| a.oidc.as_ref())
        .ok_or_else(|| {
            AuthError::Internal(
                "OIDC backend is not configured; the OIDC routes should not be mounted when OIDC is disabled".into(),
            )
        })
}

/// Helper for auth handlers: pull the OIDC sub-state off an
/// `AuthState`. Same semantics as [`require_oidc_state`] but
/// assumes the caller already extracted the sub-state.
pub fn require_oidc_state_from_auth(
    state: &crate::AuthState,
) -> Result<&crate::auth::oidc::OidcState, AuthError> {
    state.oidc.as_ref().ok_or_else(|| {
        AuthError::Internal(
            "OIDC backend is not configured; the OIDC routes should not be mounted when OIDC is disabled".into(),
        )
    })
}

/// `nagent_db::Error` → `AuthError` conversion. The DB layer
/// returns its own [`nagent_db::Error`]; this lets the auth layer
/// use `?` to bubble DB failures up through the call chain.
///
/// `nagent_db::Error::Database` now wraps a `String` (the
/// sqlx error message) rather than a raw `sqlx::Error` —
/// the server crate no longer depends on sqlx directly (plan
/// 4.A), so the conversion preserves the message verbatim
/// for the existing `IntoResponse` impl.
impl From<nagent_db::Error> for AuthError {
    fn from(e: nagent_db::Error) -> Self {
        match e {
            nagent_db::Error::Database(msg) => {
                AuthError::Internal(format!("database error: {msg}"))
            }
            nagent_db::Error::BadRequest(msg) => AuthError::BadRequest(msg),
            nagent_db::Error::Conflict(msg) => AuthError::Conflict(msg),
            nagent_db::Error::Internal(msg) => AuthError::Internal(msg),
            // A TEXT-shaped column failed to parse as a UUID. The
            // server-side thiserror preserves the display string but
            // does not leak it to the client (a schema drift is a
            // 500, not user-actionable).
            nagent_db::Error::InvalidUuid(err) => {
                AuthError::Internal(format!("invalid uuid in database column: {err}"))
            }
        }
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        use axum::Json;
        use axum::http::header::HeaderValue;
        let (status, body) = match &self {
            AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, self.to_string()),
            AuthError::Forbidden => (StatusCode::FORBIDDEN, self.to_string()),
            AuthError::BadRequest(_) => (StatusCode::BAD_REQUEST, self.to_string()),
            AuthError::Unauthenticated => (StatusCode::UNAUTHORIZED, self.to_string()),
            AuthError::AccountDisabled => (StatusCode::FORBIDDEN, self.to_string()),
            AuthError::RateLimited { retry_after_secs } => {
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(serde_json::json!({ "error": self.to_string() })),
                )
                    .into_response();
                if let Ok(v) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                    resp.headers_mut()
                        .insert(axum::http::header::RETRY_AFTER, v);
                }
                return resp;
            }
            // Plan R1a: bounded blocking-pool saturation. Surface
            // as `503 Service Unavailable` with a `Retry-After`
            // hint. The route handler can be tuned to emit `429`
            // instead when the cause is `QueueTimeout` vs
            // `QueueFull` once the variants get finer granularity.
            AuthError::Saturated => {
                let mut resp = (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({ "error": self.to_string() })),
                )
                    .into_response();
                resp.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    HeaderValue::from_static("5"),
                );
                return resp;
            }
            AuthError::Conflict(_) => (StatusCode::CONFLICT, self.to_string()),
            AuthError::NotFound => (StatusCode::NOT_FOUND, self.to_string()),
            // 502 is a server-error status, which the tail of this impl
            // would render as plain text; return early so the client
            // always gets the JSON `{"error": …}` shape the UI parses.
            AuthError::BadGateway(_) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(serde_json::json!({ "error": self.to_string() })),
                )
                    .into_response();
            }
            AuthError::Database(e) => {
                // Avoid leaking DB internals (table names, SQL
                // fragments) over the wire; log full detail and
                // surface a generic 500 message instead.
                tracing::error!(error = %e, "auth DB error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal server error".to_string(),
                )
            }
            AuthError::Crypto(_) | AuthError::Internal(_) => {
                tracing::error!(error = %self, "auth internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal server error".to_string(),
                )
            }
        };
        if status.is_server_error() {
            (status, body).into_response()
        } else {
            (status, Json(serde_json::json!({ "error": body }))).into_response()
        }
    }
}
