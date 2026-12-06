//! Integration tests for `GET /api/voice/token` (plan 1791998742957).
//!
//! The main server has no in-process voice pipeline anymore: it only
//! mints the HMAC-SHA256 JWT the browser presents to the external
//! `nagent-voice-service` (`?token=` on `/ws`, `Authorization: Bearer`
//! on `/v1/audio/*`). These tests pin the wire contract end-to-end:
//! the response shape, and that the minted token verifies under the
//! exact policy the voice service applies (audience + issuer + exp
//! with leeway, via the shared `nagent-support::jwt` codec).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use nagent_support::jwt::{self, JwtValidation};
use tower::ServiceExt;

/// Drive `GET /api/voice/token` against the default test `AppState`
/// (auth disabled, `[voice.external]` set to a dummy voice service).
async fn get_voice_token() -> (StatusCode, serde_json::Value) {
    let state = app_state().build();
    let app = build_router(state);
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/voice/token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    (status, body)
}

#[tokio::test]
async fn voice_token_endpoint_returns_external_mode_payload() {
    let (status, body) = get_voice_token().await;
    assert_eq!(status, StatusCode::OK);
    // No embedded mode anymore: the flag is always false and every
    // field is populated.
    assert_eq!(body["voice_embedded"], false);
    assert_eq!(body["ws_url"], "ws://127.0.0.1:8081/ws");
    assert_eq!(body["http_url"], "http://127.0.0.1:8081");
    assert!(
        body["token"]
            .as_str()
            .is_some_and(|t| t.split('.').count() == 3)
    );
    assert!(body["expires_at"].as_u64().is_some_and(|e| e > 0));
}

#[tokio::test]
async fn minted_token_verifies_under_the_voice_service_policy() {
    let (status, body) = get_voice_token().await;
    assert_eq!(status, StatusCode::OK);
    let token = body["token"].as_str().unwrap();
    let expires_at = body["expires_at"].as_u64().unwrap();

    // The test config's `[voice.external]` shared secret (see
    // `testing::default_test_config`).
    let secret = "t".repeat(64);
    let validation = JwtValidation {
        audience: Some("nagent-voice"),
        issuer: Some("nagent-server"),
        leeway_seconds: 30,
        require_exp: true,
    };
    let claims = jwt::decode_hs256(token, secret.as_bytes(), &validation).unwrap();
    assert_eq!(claims.aud.as_deref(), Some("nagent-voice"));
    assert_eq!(claims.iss.as_deref(), Some("nagent-server"));
    assert_eq!(claims.exp, Some(expires_at));
    // The token was minted for the anonymous marker (auth disabled in
    // the test config).
    assert_eq!(claims.sub.as_deref(), Some("anonymous"));

    // Wrong secret / audience / expired must all fail — the voice
    // service relies on these rejections.
    assert!(
        jwt::decode_hs256(token, b"wrong-secret-wrong-secret-wrong-0000", &validation).is_err()
    );
    let wrong_aud = JwtValidation {
        audience: Some("other-aud"),
        ..validation.clone()
    };
    assert!(jwt::decode_hs256(token, secret.as_bytes(), &wrong_aud).is_err());
    let expired = jwt::encode_hs256(
        &jwt::JwtClaims {
            iss: Some("nagent-server".into()),
            aud: Some("nagent-voice".into()),
            sub: Some("anonymous".into()),
            iat: Some(1_000),
            exp: Some(2_000),
        },
        secret.as_bytes(),
    )
    .unwrap();
    assert!(jwt::decode_hs256(&expired, secret.as_bytes(), &validation).is_err());
}

#[tokio::test]
async fn voice_token_503_when_external_section_missing() {
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).voice.external = None;
    let app = build_router(builder.build());
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/voice/token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn boot_fails_without_voice_external_section() {
    // Fail-closed: the server boot validates `[voice.external]`
    // (main.rs calls `cfg.voice.validate()`); a config without the
    // section is rejected.
    let cfg = nagent_server::config::VoiceConfig::default();
    let err = cfg.validate().unwrap_err();
    assert!(err.to_string().contains("voice.external"));
}
