//! `agents::routes` — read-only HTTP surface for the chat agents.
//!
//! Two routes live here:
//!
//! - `GET /v1/agents` — list every registered agent (browser UI hint,
//!   used by `Integrations` to discover tool availability).
//! - `GET /v1/agents/:name/schema` — one agent's `parameters` JSON
//!   schema, so the browser can name the exact argument keys a remote
//!   MCP tool declares instead of hardcoding them.
//!
//! AGENTS.md §9: there is deliberately no invoke route — no HTTP
//! endpoint dispatches to an agent by name, in any build. Agents are
//! invoked in-process only, by the tool loop and the blueprint
//! runtime, where the permission ladder is enforced. The chat UI
//! goes through `/v1/chat/completions`.
//!
//! Both routes moved from `llm::proxy` as part of the architecture restructuring of the
//! architecture refactor; the `llm::agents_list` name is kept as a
//! thin re-export for backward compatibility.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::json;

use crate::agents::{AgentRegistry, AgentRegistryNewtype};
use crate::llm::client::LlmError;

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

#[allow(dead_code)]
fn _phantom(_: &AgentRegistry) {}

#[allow(dead_code)]
fn _phantom_header(_: HeaderValue) {}
