//! `POST /api/chat/link-preview` — the dedicated endpoint behind the
//! chat UI's link preview. AGENTS.md §9: no HTTP route dispatches to an
//! agent by name; this handler invokes one fixed agent
//! (`link_preview`) in-process. The generic
//! `POST /v1/agents/{name}/invoke` route was deleted in every build
//! (AGENTS.md §9). Mounted on the auth-protected subtree, so `RequireAuth`
//! applies; the handler re-checks CSRF like every other non-GET.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension as AxumExtension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::AppState;
use crate::agents::{
    AgentError, AgentRegistryNewtype, ResolverSecretSource, SecretSource, UserContext,
};
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::state::{ArcServices, OptArcAuthState};

/// Upper bound on the submitted URL, mirroring the agents' own
/// argument hygiene so a huge string is rejected before any parse.
const MAX_URL_LEN: usize = 2048;

#[derive(Debug, Deserialize)]
pub struct LinkPreviewRequest {
    url: String,
}

/// `POST /api/chat/link-preview` — body `{"url": "https://…"}`.
///
/// Returns `200` with the preview object
/// (`{url, final_url, status, title, description, image_url,
/// site_name}`) directly in the body. `400` on a malformed or
/// non-http(s) URL, `403` when the egress allow-list refuses the
/// host, `404` when the `link_preview` agent is not compiled in,
/// `502` on upstream fetch failure.
pub async fn link_preview_handler(
    State(agents): State<AgentRegistryNewtype>,
    State(services): State<ArcServices>,
    State(auth_state): State<OptArcAuthState>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Json(req): Json<LinkPreviewRequest>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let url = req.url.trim();
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return Err(AuthError::BadRequest(format!(
            "`url` must be 1..={MAX_URL_LEN} chars"
        )));
    }
    let agent = agents.get("link_preview").ok_or(AuthError::NotFound)?;
    // Same `UserContext` wiring as the tool loop's direct path: the
    // credential resolver is attached when auth is on so agents that
    // read per-user secrets work; `link_preview` itself needs none.
    let resolver: Option<Arc<dyn SecretSource>> = auth_state
        .0
        .as_ref()
        .and_then(|auth| auth.credential_resolver.clone())
        .map(|r| Arc::new(ResolverSecretSource::new(r)) as _);
    let ctx = match resolver {
        Some(r) => UserContext::new(user.id, services.0.clone(), r),
        None => UserContext::for_tests(user.id, services.0.clone()),
    };
    // Plan P1-7: validate the constructed arguments before the fixed
    // in-process invoke — the URL hygiene above stays as defense in
    // depth; the schema check is the central gate every other dispatch
    // path shares.
    let args = json!({ "url": url });
    if let Err(e) = crate::agents::validate_agent_args(agent.as_ref(), &args) {
        return Err(AuthError::BadRequest(e.to_string()));
    }
    let result = agent.invoke(&ctx, args).await.map_err(|e| match e {
        AgentError::InvalidArguments(msg) => AuthError::BadRequest(msg),
        AgentError::SandboxDenied(_) => AuthError::Forbidden,
        AgentError::Upstream { status, .. } => {
            AuthError::BadGateway(format!("link preview upstream status {status}"))
        }
        AgentError::RateLimited { hint } => {
            AuthError::BadGateway(format!("link preview rate limited: {hint}"))
        }
        other => AuthError::BadGateway(other.to_string()),
    })?;
    let preview: Value = serde_json::from_str(&result)
        .map_err(|e| AuthError::BadGateway(format!("preview decode: {e}")))?;
    Ok((StatusCode::OK, Json(preview)).into_response())
}

/// Build the link-preview router. Empty when no agent registry is
/// wired (`agents.enabled = false`), so the endpoint 404s.
pub fn build_link_preview_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.agents.is_none() {
        return Router::new();
    }
    Router::new().route("/api/chat/link-preview", post(link_preview_handler))
}
