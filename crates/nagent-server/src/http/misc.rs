//! Public misc handlers — `/`, `/static/*`, `/healthz`,
//! `/api/version`.
//!
//! These used to live in `stt::ws_handler` when the STT pipeline was
//! the only thing the server did. They never depended on the STT
//! state, so they moved here (plan 1791998742957): this binary has no
//! `stt` module at all but still needs the index page, the static
//! assets and the health probe.

use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;

use crate::version::VersionInfo;

/// Static handler for `/` and `/index.html`. Feature flags
/// (e.g. documents enabled) are served via `GET /api/features`
/// instead of being inlined into the HTML — the browser fetches
/// the endpoint once after `/api/me` succeeds and uses the JSON
/// to drive UI visibility. Inlining was CSP-hostile (every inline
/// `<script>` needed a nonce) and required a per-request string
/// copy of the index HTML.
///
/// Respects `If-None-Match` against the per-file ETag so repeat
/// visits land on a `304 Not Modified` instead of a full
/// re-download.
pub async fn index_handler(headers: HeaderMap) -> impl IntoResponse {
    crate::http::static_assets::serve("index.html", headers.get(axum::http::header::IF_NONE_MATCH))
}

/// Static handler for `/static/*`. Path is the remainder after `/static/`.
pub async fn static_path_handler(
    Path(path): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    crate::http::static_assets::serve(&path, headers.get(axum::http::header::IF_NONE_MATCH))
}

/// `GET /healthz` — liveness/readiness probe.
///
/// Registered unconditionally. There is no in-process STT in this
/// binary (the voice pipeline lives in `nagent-voice-service`), so the
/// server is ready as soon as it is up.
pub async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

/// `GET /api/version` — reports the backend crate version and the
/// content hash of the embedded frontend assets.
///
/// The browser reads `/static/version.txt` on page load to learn which
/// frontend bundle it is currently running, then polls this endpoint to
/// detect when the server has been rebuilt with newer assets and the
/// page should be reloaded.
pub async fn version_handler() -> impl IntoResponse {
    let info = VersionInfo::current();
    // Explicit JSON content type so a manual `curl` inspection works
    // without having to chase down axum's default negotiation.
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    // Disable caching: a stale "everything is fine" answer would be
    // worse than useless, it would defeat the whole point of the check.
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    let body = serde_json::to_vec(&info)
        .unwrap_or_else(|e| panic!("VersionInfo serialization failed (this is a bug): {e}"));
    (headers, body)
}
