//! `mcp` agent family (plan 1796030114001) — remote MCP servers
//! projected into the [`AgentRegistry`](crate::agents::AgentRegistry)
//! as `mcp_<server>_<tool>` agents.
//!
//! nagent stays the orchestrator: it is an **MCP client** (the
//! official `rmcp` SDK, streamable-HTTP transport only) and the
//! remote server's `tools/list` / `tools/call` map 1:1 onto the
//! [`Agent`](crate::agents::Agent) trait:
//!
//! | MCP | `Agent` |
//! | --- | --- |
//! | `tools/list` name / description / inputSchema | `name()` / `description()` / `parameters_schema()` |
//! | `tools/call` | `invoke()` |
//! | annotations `destructiveHint` / `openWorldHint` | `requires_confirmation()` → `NeedsConfirmation` |
//! | remote content by definition | `untrusted_output() = true` |
//!
//! ## Two endpoint kinds
//!
//! - [`McpEndpoint::Static`] — operator-configured server
//!   (`[agents.mcp].servers[]`), discovered at boot.
//! - [`McpEndpoint::User`] — per-user server (row in the
//!   `mcp_servers` table + bearer token in the credentials vault
//!   under service `mcp_<name>`), resolved per call through the
//!   [`McpServerSource`] capability trait. The vault token is read
//!   via `UserContext::secret(...)` so it only ever travels in the
//!   `Authorization` header of the MCP request — never in a URL,
//!   log line, or error string (AGENTS.md §6).
//!
//! ## Hardening
//!
//! - Every endpoint URL passes the shared egress pre-flight
//!   (`EgressClient::validate` — scheme allowlist, DNS resolve,
//!   SSRF IP blocklist) plus the hostname allowlist; the reqwest
//!   client handed to rmcp follows redirects only onto
//!   allowlisted / non-blocked-literal hosts.
//! - `tools/list` payload and `tools/call` results are byte-capped
//!   (`max_schema_bytes` / `max_output_bytes`); remote descriptions
//!   and outputs are untrusted, so outputs always go through the
//!   untrusted-input fence in the tool loop.
//! - Tool and server names are sanitised to `[a-z0-9_]` before they
//!   land in the agent name, so a hostile server cannot shadow a
//!   built-in tool: it always registers as `mcp_<server>_<tool>`.

pub mod agent;
pub mod client;
pub mod oauth;

pub use agent::{McpEndpoint, McpToolAgent, sanitize_slug};
pub use client::{McpClient, McpClientCache, McpConnectParams, McpToolSpec, build_http_client};
pub use oauth::{RefreshedOAuthTokens, refresh_oauth_tokens, token_expires_within};

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use crate::agents::AgentError;
use crate::config::McpUserServer;

// ---------------------------------------------------------------------------
// Per-user server source (capability trait)
// ---------------------------------------------------------------------------

/// What the MCP agents need from the server crate to resolve a
/// per-user MCP server row at invoke time. The crate boundary is
/// the same as [`SecretSource`](crate::agents::SecretSource): the
/// agents crate never sees the DB; the impl lives in
/// `nagent-server` and reads the `mcp_servers` table.
///
/// Installed once at boot via [`set_mcp_server_source`] (same
/// process-wide pattern as the email wire impls), because
/// `UserContext` is constructed per tool round and threading a new
/// constructor parameter through the tool loop would be far more
/// invasive than the value it buys.
#[async_trait]
pub trait McpServerSource: Send + Sync {
    /// Resolve the MCP server row `name` for `user_id`. Returns
    /// `Ok(None)` when the user has not registered that server (the
    /// agent then fails closed with a clear tool error).
    async fn server(&self, user_id: Uuid, name: &str) -> Result<Option<McpUserServer>, AgentError>;
}

static MCP_SERVER_SOURCE: std::sync::RwLock<Option<Arc<dyn McpServerSource>>> =
    std::sync::RwLock::new(None);

/// Install the process-wide [`McpServerSource`]. Panics on
/// double-installation so a boot-loop wiring bug surfaces
/// immediately (same contract as `set_email_imap_impl`).
pub fn set_mcp_server_source(source: Arc<dyn McpServerSource>) {
    let mut guard = MCP_SERVER_SOURCE
        .write()
        .expect("mcp server source lock poisoned");
    assert!(
        guard.is_none(),
        "set_mcp_server_source called twice — boot wiring bug"
    );
    *guard = Some(source);
}

/// Borrow the installed [`McpServerSource`], if any. `None` when the
/// `mcp-agent` feature is off or the server crate never installed
/// one — per-user MCP agents then fail closed.
pub fn mcp_server_source() -> Option<Arc<dyn McpServerSource>> {
    MCP_SERVER_SOURCE
        .read()
        .expect("mcp server source lock poisoned")
        .clone()
}
