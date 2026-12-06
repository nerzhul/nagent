//! JWT authentication for `nagent-voice-service` (plan
//! 1791998742957).
//!
//! The browser never sends its nagent session cookie to the voice
//! service (different origin). Instead, the main server mints a
//! short-lived HS256 JWT (`GET /api/voice/token`) and the browser
//! presents it:
//!
//! - on the WebSocket upgrade as `GET /ws?token=<jwt>`;
//! - on the TTS HTTP routes as `Authorization: Bearer <jwt>`.
//!
//! Verification is delegated to [`nagent_support::jwt`] (the
//! `jsonwebtoken` crate underneath): HMAC-SHA256 signature, `aud` +
//! `iss` match, `exp` required, clock-skew leeway from
//! `[auth].leeway_seconds`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Json, Response};
use nagent_support::jwt::{self, JwtClaims, JwtError, JwtValidation};

use crate::config::AuthSection;

/// Resolved auth state shared by the WS upgrade and the HTTP
/// bearer middleware.
#[derive(Clone)]
pub struct AuthState {
    secret: Arc<Vec<u8>>,
    audience: String,
    issuer: String,
    leeway_seconds: u64,
    allowed_origins: Arc<Vec<String>>,
}

impl std::fmt::Debug for AuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthState")
            .field("secret", &"<redacted>")
            .field("audience", &self.audience)
            .field("issuer", &self.issuer)
            .field("leeway_seconds", &self.leeway_seconds)
            .field("allowed_origins", &self.allowed_origins)
            .finish()
    }
}

impl AuthState {
    pub fn from_section(section: &AuthSection) -> Self {
        Self {
            secret: Arc::new(
                section
                    .shared_secret
                    .clone()
                    .unwrap_or_default()
                    .into_bytes(),
            ),
            audience: section.token_audience.clone(),
            issuer: section.expected_issuer.clone(),
            leeway_seconds: section.leeway_seconds,
            allowed_origins: Arc::new(section.allowed_origins.clone()),
        }
    }

    /// Verify a JWT and return its claims. `exp` is required, `aud`
    /// and `iss` must match the configured values, and the leeway
    /// absorbs clock skew.
    pub fn verify(&self, token: &str) -> Result<JwtClaims, JwtError> {
        jwt::decode_hs256(
            token,
            &self.secret,
            &JwtValidation {
                audience: Some(&self.audience),
                issuer: Some(&self.issuer),
                leeway_seconds: self.leeway_seconds,
                require_exp: true,
            },
        )
    }

    /// Extract `Bearer <token>` from the `Authorization` header.
    pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
        let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
        raw.strip_prefix("Bearer ")
    }

    /// Extract the `token` query parameter from a raw query string
    /// (`token=<jwt>&…`). Used by the WS upgrade.
    pub fn ws_token(query: Option<&str>) -> Option<String> {
        let query = query?;
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=')
                && key == "token"
            {
                return Some(value.to_string());
            }
        }
        None
    }

    /// WS / HTTP origin check: when the request carries an `Origin`
    /// header (every browser request does), it must be in
    /// `allowed_origins`. Requests without `Origin` (curl, tests,
    /// non-browser clients) pass — the JWT is the actual
    /// credential. An empty allowlist rejects every browser origin
    /// (fail-closed).
    pub fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
            return true;
        };
        self.allowed_origins.iter().any(|o| o == origin)
    }

    /// The CORS allowlist, as header values.
    pub fn cors_origins(&self) -> Vec<axum::http::HeaderValue> {
        self.allowed_origins
            .iter()
            .filter_map(|o| axum::http::HeaderValue::from_str(o).ok())
            .collect()
    }
}

/// 401 body. Never includes the token or the secret.
fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "invalid or missing voice token" })),
    )
        .into_response()
}

/// axum middleware gating the `/v1/audio/*` routes behind
/// `Authorization: Bearer <jwt>`. OPTIONS preflight passes through —
/// the CORS layer answers it. On success the verified claims are
/// injected into the request extensions.
pub async fn bearer_auth_middleware(
    State(auth): State<Arc<AuthState>>,
    mut req: axum::extract::Request,
    next: Next,
) -> Response {
    if req.method() == axum::http::Method::OPTIONS {
        return next.run(req).await;
    }
    if !auth.origin_allowed(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "origin not allowed" })),
        )
            .into_response();
    }
    let Some(token) = AuthState::bearer_token(req.headers()) else {
        return unauthorized();
    };
    match auth.verify(token) {
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(_) => unauthorized(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AuthSection;

    fn section() -> AuthSection {
        AuthSection {
            shared_secret: Some("s".repeat(64)),
            token_audience: "nagent-voice".into(),
            expected_issuer: "nagent-server".into(),
            leeway_seconds: 30,
            allowed_origins: vec!["http://localhost:8080".into()],
        }
    }

    fn mint(auth: &AuthState, aud: &str, iss: &str, exp_offset: i64) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let claims = JwtClaims {
            iss: Some(iss.into()),
            aud: Some(aud.into()),
            sub: Some("sess".into()),
            iat: Some(now as u64),
            exp: Some((now + exp_offset) as u64),
        };
        jwt::encode_hs256(&claims, &auth.secret).unwrap()
    }

    #[test]
    fn valid_token_verifies() {
        let auth = AuthState::from_section(&section());
        let token = mint(&auth, "nagent-voice", "nagent-server", 3600);
        let claims = auth.verify(&token).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("sess"));
    }

    #[test]
    fn wrong_audience_issuer_and_expiry_rejected() {
        let auth = AuthState::from_section(&section());
        let wrong_aud = mint(&auth, "other", "nagent-server", 3600);
        assert!(matches!(
            auth.verify(&wrong_aud),
            Err(JwtError::AudienceMismatch)
        ));
        let wrong_iss = mint(&auth, "nagent-voice", "other", 3600);
        assert!(matches!(
            auth.verify(&wrong_iss),
            Err(JwtError::IssuerMismatch)
        ));
        let expired = mint(&auth, "nagent-voice", "nagent-server", -3600);
        assert!(matches!(auth.verify(&expired), Err(JwtError::Expired)));
    }

    #[test]
    fn ws_token_extraction() {
        assert_eq!(
            AuthState::ws_token(Some("foo=1&token=abc.def.ghi&bar=2")).as_deref(),
            Some("abc.def.ghi")
        );
        assert_eq!(AuthState::ws_token(Some("token=x")).as_deref(), Some("x"));
        assert_eq!(AuthState::ws_token(Some("foo=1")), None);
        assert_eq!(AuthState::ws_token(None), None);
    }

    #[test]
    fn origin_check() {
        let auth = AuthState::from_section(&section());
        let mut headers = HeaderMap::new();
        assert!(auth.origin_allowed(&headers), "no Origin header passes");
        headers.insert(header::ORIGIN, "http://localhost:8080".parse().unwrap());
        assert!(auth.origin_allowed(&headers));
        headers.insert(header::ORIGIN, "https://evil.example.com".parse().unwrap());
        assert!(!auth.origin_allowed(&headers));
    }
}
