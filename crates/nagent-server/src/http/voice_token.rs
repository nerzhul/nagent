//! `GET /api/voice/token` — mints the short-lived HMAC-SHA256 JWT the
//! browser presents to the external `nagent-voice-service`
//! (plan 1791998742957).
//!
//! Mounted in the protected subtree (same auth envelope as
//! `/api/features`): the browser's session cookie (or bearer) is
//! required when `auth.enabled = true`.
//!
//! ## Wire shape
//!
//! ```http
//! GET /api/voice/token
//! Cookie: nagent_session=<id>
//!
//! 200 OK
//! {
//!   "voice_embedded": false,
//!   "ws_url": "ws://127.0.0.1:8081/ws",
//!   "http_url": "http://127.0.0.1:8081",
//!   "token": "<HS256 JWT>",
//!   "expires_at": 1791999999
//! }
//! ```
//!
//! There is no embedded voice mode anymore (plan 1791998742957,
//! amended): `voice_embedded` is always `false` and every field is
//! populated. `sub` carries the session id read from the cookie,
//! `iss`/`aud` come from `[voice.external]`. When the section is
//! missing the handler answers `503` (the build refuses to boot
//! without it, so this is a defensive path only).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde::Serialize;

use crate::AppState;
use crate::config::VoiceExternalConfig;
use nagent_support::jwt::{self, JwtClaims};

/// Mint the voice JWT for one session.
///
/// Returns `(token, expires_at)`. The claims are
/// `{ iss, aud, sub, iat, exp }` with `iss`/`aud` from
/// `[voice.external]` and `sub` = the caller's session id.
pub(crate) fn mint_voice_token(
    ext: &VoiceExternalConfig,
    sub: &str,
    now: u64,
) -> Result<(String, u64), jwt::JwtError> {
    let expires_at = now.saturating_add(ext.token_ttl_seconds);
    let claims = JwtClaims {
        iss: Some(ext.issuer.clone()),
        aud: Some(ext.token_audience.clone()),
        sub: Some(sub.to_string()),
        iat: Some(now),
        exp: Some(expires_at),
    };
    let token = jwt::encode_hs256(&claims, ext.shared_secret.as_bytes())?;
    Ok((token, expires_at))
}

/// Response body of `GET /api/voice/token`.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceTokenResponse {
    /// Always `false`: this binary never embeds the voice pipeline
    /// (plan 1791998742957). Kept in the response so the frontend has
    /// a single code path.
    pub voice_embedded: bool,
    /// WebSocket URL of the external voice service (`…/ws`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    /// HTTP base URL of the external voice service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_url: Option<String>,
    /// The minted HS256 JWT. Delivered once per page load over the
    /// authenticated main-server channel; the browser then presents
    /// it to the voice service (`?token=` on `/ws`,
    /// `Authorization: Bearer` on `/v1/audio/*`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `exp` of the minted token, as Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// `GET /api/voice/token` — see the module docs for the wire shape.
pub async fn voice_token_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some(ext) = state.config.voice.external.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "voice external mode is not configured ([voice.external] missing)"
            })),
        )
            .into_response();
    };
    // `sub` = the session id read from the cookie (or bearer). The
    // voice service is stateless and does not resolve it; the claim
    // exists for logging/auditing on the voice side. When auth is
    // disabled there is no session — use a fixed anonymous marker.
    let sub =
        crate::auth::session::extract_session_token(&headers, state.config.auth.cookie_name())
            .map(|s| s.token)
            .unwrap_or_else(|| "anonymous".to_string());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    match mint_voice_token(ext, &sub, now) {
        Ok((token, expires_at)) => Json(VoiceTokenResponse {
            voice_embedded: false,
            ws_url: Some(ext.ws_url.clone()),
            http_url: Some(ext.http_url.clone()),
            token: Some(token),
            expires_at: Some(expires_at),
        })
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("failed to mint voice token: {e}") })),
        )
            .into_response(),
    }
}

/// Build the `/api/voice/token` route. Mounted unconditionally in the
/// protected subtree.
pub fn build_voice_token_router(state: Arc<AppState>) -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/api/voice/token", axum::routing::get(voice_token_handler))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nagent_support::jwt::JwtValidation;

    fn ext() -> VoiceExternalConfig {
        VoiceExternalConfig {
            url: "http://127.0.0.1:8081".into(),
            ws_url: "ws://127.0.0.1:8081/ws".into(),
            http_url: "http://127.0.0.1:8081".into(),
            shared_secret: "s".repeat(64),
            token_audience: "nagent-voice".into(),
            token_ttl_seconds: 3_600,
            issuer: "nagent-server".into(),
        }
    }

    #[test]
    fn minted_token_verifies_with_the_voice_service_policy() {
        // The voice service verifies with aud+iss+exp and a leeway —
        // this is the exact contract (same nagent_support::jwt codec,
        // same policy fields as nagent-voice-service's AuthState). The
        // codec checks against the wall clock, so mint "now".
        let ext = ext();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (token, expires_at) = mint_voice_token(&ext, "session-abc", now).unwrap();
        assert_eq!(expires_at, now + 3_600);
        let v = JwtValidation {
            audience: Some("nagent-voice"),
            issuer: Some("nagent-server"),
            leeway_seconds: 30,
            require_exp: true,
        };
        let claims = jwt::decode_hs256(&token, ext.shared_secret.as_bytes(), &v).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("session-abc"));
        assert_eq!(claims.exp, Some(expires_at));
        // Wrong secret / audience / expired must fail.
        assert!(jwt::decode_hs256(&token, b"wrong-secret-wrong-secret-wrong-00", &v).is_err());
        let v2 = JwtValidation {
            audience: Some("other"),
            ..v.clone()
        };
        assert!(jwt::decode_hs256(&token, ext.shared_secret.as_bytes(), &v2).is_err());
        let expired = jwt::encode_hs256(
            &JwtClaims {
                iss: Some("nagent-server".into()),
                aud: Some("nagent-voice".into()),
                sub: Some("session-abc".into()),
                iat: Some(now.saturating_sub(7_200)),
                exp: Some(now.saturating_sub(3_600)),
            },
            ext.shared_secret.as_bytes(),
        )
        .unwrap();
        assert!(jwt::decode_hs256(&expired, ext.shared_secret.as_bytes(), &v).is_err());
    }

    #[test]
    fn response_serializes_all_fields_in_external_mode() {
        let resp = VoiceTokenResponse {
            voice_embedded: false,
            ws_url: Some("ws://127.0.0.1:8081/ws".into()),
            http_url: Some("http://127.0.0.1:8081".into()),
            token: Some("abc.def.ghi".into()),
            expires_at: Some(42),
        };
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["voice_embedded"], false);
        assert_eq!(v["ws_url"], "ws://127.0.0.1:8081/ws");
        assert_eq!(v["expires_at"], 42);
    }
}
