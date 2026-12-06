//! axum router assembly for the voice service (plan 1791998742957).
//!
//! Routes:
//!
//! - `GET /healthz` — always mounted, no auth (k8s probe target);
//! - `GET /ws` — STT WebSocket upgrade, auth via `?token=<JWT>`,
//!   mounted only when `[stt].enabled = true`;
//! - `POST /v1/audio/speech`, `GET /v1/audio/voices` — TTS, auth via
//!   `Authorization: Bearer <JWT>`, mounted only when
//!   `[tts].enabled = true`;
//! - `OPTIONS *` — CORS preflight, answered by the CORS layer from
//!   `[auth].allowed_origins`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};

use crate::auth::{AuthState, bearer_auth_middleware};
use crate::state::VoiceState;

/// `GET /healthz` — 200 when the process is up. With STT wired but
/// still loading the model, 503 (mirrors the main server's probe
/// semantics).
pub async fn healthz(
    axum::extract::State(state): axum::extract::State<Arc<VoiceState>>,
) -> impl axum::response::IntoResponse {
    let ready = state
        .stt
        .as_ref()
        .is_none_or(|stt| stt.ready.load(std::sync::atomic::Ordering::Acquire));
    if ready {
        (StatusCode::OK, "ok")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "starting")
    }
}

/// Build the CORS layer from `[auth].allowed_origins`. An empty
/// allowlist permits no browser origin (fail-closed); non-browser
/// clients are unaffected because they send no `Origin` header.
fn cors_layer(auth: &AuthState) -> tower_http::cors::CorsLayer {
    tower_http::cors::CorsLayer::new()
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
        ])
        .allow_credentials(false)
        // An empty list matches no origin (fail-closed); non-browser
        // clients are unaffected because they send no `Origin` header.
        .allow_origin(auth.cors_origins())
}

/// Build the full router around the shared [`VoiceState`].
pub fn build_router(state: Arc<VoiceState>) -> Router {
    let mut app = Router::new().route("/healthz", get(healthz));

    if state.stt.is_some() {
        app = app.route("/ws", get(crate::stt::ws_handler::ws_upgrade));
    }

    if state.tts.is_some() {
        let tts_routes = Router::new()
            .route("/v1/audio/speech", post(crate::tts_routes::audio_speech))
            .route("/v1/audio/voices", get(crate::tts_routes::audio_voices))
            .route_layer(axum::middleware::from_fn_with_state(
                state.auth.clone(),
                bearer_auth_middleware,
            ));
        app = app.merge(tts_routes);
    }

    app.layer(cors_layer(&state.auth)).with_state(state)
}
