//! `agents::routes` — direct HTTP surface for the chat agents.
//!
//! Three routes live here:
//!
//! - `GET /v1/agents` — list every registered agent (browser UI hint,
//!   used by `Integrations` to discover tool availability).
//! - `GET /v1/agents/:name/schema` — one agent's `parameters` JSON
//!   schema, so the browser can name the exact argument keys a remote
//!   MCP tool declares instead of hardcoding them.
//! - `POST /v1/agents/:name/invoke` — direct agent invocation used by
//!   curl, the integration tests, and any non-streaming consumer. The
//!   chat UI goes through `/v1/chat/completions` instead so the SSE
//!   stream stays consistent.
//!
//! Both routes moved from `llm::proxy` as part of the architecture restructuring of the
//! architecture refactor; the `llm::agents_list` / `llm::agent_invoke`
//! names are kept as thin re-exports for backward compatibility.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::agents::{
    AgentError, AgentRegistry, AgentRegistryNewtype, ResolverSecretSource, SecretSource,
    UserContext,
};
use crate::llm::client::LlmError;
use crate::state::{ArcServices, OptArcAuthState};

/// `GET /v1/agents` — list every agent registered on this server.
///
/// Returns an empty array when agents are disabled (so the browser
/// can render the "no agents" hint without special-casing 404).
pub async fn agents_list(State(agents): State<AgentRegistryNewtype>) -> Result<Response, LlmError> {
    let body = json!({ "data": agents.list() }).to_string();
    Ok(json_response(body))
}

/// `GET /v1/agents/:name/schema` — the `parameters` JSON schema of one
/// registered agent.
///
/// The PR dashboard builds its "Create Stories" prompt client-side,
/// and an MCP tool's argument names come from the remote server
/// (`team_id`, `group_id`, …), so the client cannot hardcode them: it
/// reads them back from here. 404 for an unknown agent name.
pub async fn agent_schema(
    State(agents): State<AgentRegistryNewtype>,
    Path(name): Path<String>,
) -> Result<Response, LlmError> {
    let agent = agents
        .get(&name)
        .ok_or_else(|| LlmError::AgentNotFound(name.clone()))?;
    let body = json!({
        "name": agent.name(),
        "parameters": agent.parameters_schema(),
    })
    .to_string();
    Ok(json_response(body))
}

fn json_response(body: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .expect("static response builder is valid")
}

/// `POST /v1/agents/:name/invoke` — direct agent invocation.
///
/// Body shape: `{"arguments": {...}}`. Returns
/// `{"name": "<agent>", "result": "<json string>"}` on success, or
/// an [`LlmError`] mapped to the appropriate HTTP status on failure
/// (400 for invalid args, 404 for unknown agent, 502 for upstream).
///
/// Takes `AgentRegistry` directly (Arc-wrapped internally) and
/// `ArcServices` (the newtype wrapper for `Arc<ServiceRegistry>`)
/// so the per-user catalog is available for `UserContext`.
pub async fn agent_invoke(
    State(agents): State<AgentRegistryNewtype>,
    State(services): State<ArcServices>,
    State(auth_state): State<OptArcAuthState>,
    auth_user: Option<axum::Extension<crate::auth::session::AuthUser>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Result<Response, LlmError> {
    let agent = agents
        .get(&name)
        .ok_or_else(|| LlmError::AgentNotFound(name.clone()))?;

    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|e| LlmError::BadRequest(format!("invalid json body: {e}")))?;
    let args = parsed
        .get("arguments")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));

    // SEV 2 fix: thread the authenticated user id into the
    // `UserContext` so per-user agents (currently
    // `read_document`) can scope their lookups. `auth_user` is
    // `None` on the `auth.enabled = false` trust boundary (and
    // on the integration tests that don't mount `RequireAuth`);
    // fall back to `Uuid::nil()` so per-user agents surface a
    // clear tool error instead of panicking.
    let user_id = auth_user
        .map(|axum::Extension(u)| u.id)
        .unwrap_or_else(uuid::Uuid::nil);
    // Same wiring the tool loop does (see `llm::tool_loop`):
    // wrap the boot-time `CredentialResolver` in a
    // `ResolverSecretSource` and hand it to `UserContext` so
    // per-user agents that read `ctx.secret(...)`
    // (`caldav_list_events`, `x_timeline`, …) actually hit the
    // vault. `None` on the `auth.enabled = false` path —
    // `UserContext::secret` then returns `CredentialsMissing`
    // without touching the DB, which is the right behaviour on
    // that trust boundary.
    let resolver: Option<Arc<dyn SecretSource>> = auth_state
        .0
        .as_ref()
        .and_then(|auth| auth.credential_resolver.clone())
        .map(|r| Arc::new(ResolverSecretSource::new(r)) as _);
    let ctx = match resolver {
        Some(r) => UserContext::new(user_id, services.0.clone(), r),
        None => UserContext::for_tests(user_id, services.0.clone()),
    };

    match agent.invoke(&ctx, args).await {
        Ok(result) => {
            let body = json!({ "name": name, "result": result }).to_string();
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::from(body))
                .expect("static response builder is valid"))
        }
        // Map agent-level errors to HTTP statuses that match the
        // chat-completions surface so clients can use the same error
        // handling regardless of which path they hit.
        Err(AgentError::InvalidArguments(msg)) | Err(AgentError::SandboxDenied(msg)) => {
            Err(LlmError::BadRequest(msg))
        }
        Err(AgentError::Upstream { status, body }) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            Err(LlmError::Upstream { status, body })
        }
        // `ResponseExceeded` only escapes the agent when the LLM-driven
        // /v1/agents/:name/invoke path is used directly (curl, tests).
        // The chat-completions path catches it inside the tool loop
        // before this match runs and either retries or surfaces it as
        // a `[error] response exceeded max_bytes=…` tool result.
        Err(AgentError::ResponseExceeded { budget }) => Err(LlmError::BadRequest(format!(
            "response exceeded max_bytes={budget}"
        ))),
        Err(AgentError::AgentFailed(msg)) => Err(LlmError::BadRequest(msg)),
        // Upstream rate limit (GitHub 403/429 with
        // `X-RateLimit-Remaining: 0`) — surfaced as a 429-class
        // signal with the retry hint so clients can back off.
        Err(AgentError::RateLimited { hint }) => Err(LlmError::Upstream {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: hint,
        }),
        // Per-user credentials not configured / decrypt failed —
        // surfaced as 400 with a stable message so the chat UI can
        // detect it and offer a "configure integration" link.
        Err(AgentError::CredentialsMissing { service, .. })
        | Err(AgentError::CredentialsDecryptFailed { service, .. }) => Err(LlmError::BadRequest(
            format!("credentials not configured for service={service}"),
        )),
    }
}

// `AgentRegistry` is part of the public surface — the routes above
// only access it indirectly through `state.agents`, but downstream
// tests want to construct one in isolation. The `_phantom` keeps the
// import alive if a refactor removes the only direct use.
#[allow(dead_code)]
fn _phantom(_: &AgentRegistry) {}

// `HeaderValue` is referenced indirectly via axum builders; keep the
// import in scope for future response-header tweaks.
#[allow(dead_code)]
fn _phantom_header(_: HeaderValue) {}
