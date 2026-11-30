//! Server-side glue for the `mcp_*` agents (plan 1796030114001).
//!
//! - [`McpState`] — the registry handle + live-client cache + the
//!   global config, stored on `AppState`. Holds the per-user
//!   discovery catalog so a server name shared by several users is
//!   unregistered only when its last owner deletes it.
//! - [`register_operator_servers`] — boot-time discovery of the
//!   `[agents.mcp].servers[]` entries, called from `app::build_app`
//!   right after `agents::build_registry` and before the BM25 router
//!   is built (so operator tools land in the router index too).
//! - [`register_user_server`] / [`unregister_user_server`] — the
//!   runtime path used by the `/v1/mcp/servers` CRUD routes: connect,
//!   `tools/list`, push one `McpToolAgent` per tool into the global
//!   registry, and index it in the BM25 router.
//! - [`DbMcpServerSource`] — the [`McpServerSource`] impl installed
//!   process-wide at boot; resolves a per-user server row from
//!   `mcp_servers` at invoke time.
//!
//! Per-user bearer tokens live in the credentials vault under service
//! `mcp_<name>`, field `access_token` — never in `mcp_servers`, never
//! in a log or an error string (AGENTS.md §6).

pub mod oauth;
pub mod routes;

use std::sync::Arc;

use dashmap::DashMap;
use nagent_agents::agents::mcp::{
    mcp_server_source, set_mcp_server_source, McpClientCache, McpEndpoint, McpServerSource,
    McpToolAgent, McpToolSpec,
};
use nagent_agents::tools_router::ToolsRouter;
use nagent_agents::{Agent, AgentError, AgentRegistry, McpAgentConfig, McpAuthKind, McpUserServer};
use uuid::Uuid;

/// Shared MCP state on `AppState`.
#[derive(Clone)]
pub struct McpState {
    /// Clone of the global registry (shares the inner list), so CRUD
    /// routes can push / remove `mcp_*` agents at runtime.
    pub registry: AgentRegistry,
    /// Live MCP client cache (one connection per endpoint).
    pub clients: Arc<McpClientCache>,
    /// Global knobs (`[agents.mcp]`).
    pub cfg: Arc<McpAgentConfig>,
    /// Per-user discovery catalog: `(user_id, server_name)` → the
    /// tool specs discovered at registration time. Used to decide
    /// whether a server name still has an owner before its agents
    /// are removed from the global registry.
    pub catalog: Arc<McpCatalog>,
    /// OAuth dance state for per-user servers (`/api/auth/mcp/...`),
    /// attached at boot when the auth backend + credentials key exist.
    pub oauth: Option<Arc<oauth::McpOAuthState>>,
}

/// `(user_id, server_name)` → discovered tool specs.
pub type McpCatalog = DashMap<(Uuid, String), Arc<Vec<McpToolSpec>>>;

impl std::fmt::Debug for McpState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpState")
            .field("registry_len", &self.registry.len())
            .field("catalog_len", &self.catalog.len())
            .finish()
    }
}

/// Build the [`McpState`] for boot. `None` when agents are disabled
/// or the `mcp-agent` feature is off.
pub fn build_mcp_state(registry: &AgentRegistry, cfg: &nagent_agents::McpAgentConfig) -> McpState {
    McpState {
        registry: registry.clone(),
        clients: Arc::new(McpClientCache::new()),
        cfg: Arc::new(cfg.clone()),
        catalog: Arc::new(DashMap::new()),
        oauth: None,
    }
}

impl McpState {
    /// Attach the OAuth dance state (called from `app::build_app`
    /// when the auth store + credentials key are available).
    pub fn with_oauth(mut self, oauth: oauth::McpOAuthState) -> Self {
        self.oauth = Some(Arc::new(oauth));
        self
    }
}

/// Boot-time registration of the operator-level servers
/// (`[agents.mcp].servers[]`). Each server is probed concurrently
/// with the configured connect timeout; a server that is unreachable
/// or refuses the SSRF pre-flight is skipped with a `warn` log and
/// contributes zero agents (the registry simply does not list them —
/// the operator sees the warning at boot).
pub async fn register_operator_servers(state: &McpState) {
    let servers: Vec<_> = state
        .cfg
        .servers
        .iter()
        .filter(|s| s.enabled)
        .cloned()
        .collect();
    if servers.is_empty() {
        return;
    }
    let mut handles = Vec::new();
    for server in servers {
        let state = state.clone();
        let server_name = server.name.clone();
        handles.push(tokio::spawn(async move {
            match register_server_tools(&state, &server, None).await {
                Ok(reg) => {
                    tracing::info!(
                        server = %reg.server_name,
                        tools = ?reg.agent_names,
                        "mcp: operator server registered"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        server = %server_name,
                        error = %e,
                        "mcp: operator server skipped at boot (unreachable or policy-refused); \
                         will not be retried until restart"
                    );
                }
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

/// Outcome of one server registration.
#[derive(Debug)]
pub struct Registration {
    pub server_name: String,
    pub agent_names: Vec<String>,
}

/// Connect to one operator-configured MCP server, list its tools
/// (allowlist-filtered), and push one `McpToolAgent` per tool into
/// the global registry + BM25 router. Idempotent: agents previously
/// registered under the same `mcp_<server>_` prefix are removed
/// first. Used at boot by [`register_operator_servers`].
pub async fn register_server_tools(
    state: &McpState,
    server: &nagent_agents::McpServerConfig,
    router: Option<&Arc<ToolsRouter>>,
) -> Result<Registration, AgentError> {
    let mut allowlist = state.cfg.allowlist.clone();
    allowlist.extend(server.host_allowlist.iter().cloned());
    register_with_endpoint(
        state,
        None,
        &server.name,
        &server.url,
        server.token.clone(),
        &allowlist,
        &server.tool_allowlist,
        McpEndpoint::Static(server.clone()),
        router,
    )
    .await
}

/// Lower-level registration with explicit connection params — used
/// by the CRUD routes for per-user servers (row + vault token
/// resolved by the handler).
#[allow(clippy::too_many_arguments)]
pub async fn register_with_endpoint(
    state: &McpState,
    user_id: Option<Uuid>,
    server_name: &str,
    url: &str,
    token: Option<secrecy::SecretString>,
    allowlist: &[String],
    tool_allowlist: &[String],
    endpoint: McpEndpoint,
    router: Option<&Arc<ToolsRouter>>,
) -> Result<Registration, AgentError> {
    let cache_key = match user_id {
        Some(uid) => format!("user:{uid}:{server_name}"),
        None => format!("op:{server_name}"),
    };
    let cfg = Arc::clone(&state.cfg);
    let url_owned = url.to_string();
    let token_clone = token.clone();
    let allowlist_owned = allowlist.to_vec();
    let client = state
        .clients
        .get_or_build(&cache_key, move || {
            let url = url_owned.clone();
            let token = token_clone.clone();
            let allowlist = allowlist_owned.clone();
            Box::pin(async move {
                nagent_agents::agents::mcp::McpClient::connect(
                    nagent_agents::agents::mcp::McpConnectParams::from_config(
                        &cfg,
                        &url,
                        token,
                        allowlist,
                        "nagent-mcp",
                    ),
                )
                .await
            })
        })
        .await?;
    let tools = client.list_tools().await?;
    let tools: Vec<McpToolSpec> = tools
        .iter()
        .filter(|t| tool_allowlist.is_empty() || tool_allowlist.iter().any(|a| a == &t.name))
        .cloned()
        .collect();

    // Idempotent re-registration: drop the previous agents for this
    // server name first.
    let prefix = format!(
        "mcp_{}_",
        nagent_agents::agents::mcp::sanitize_slug(server_name)
    );
    let mut registry = state.registry.clone();
    registry.remove_prefix(&prefix);
    if let Some(router) = router {
        router.remove_prefix(&prefix);
    }

    let mut agent_names = Vec::with_capacity(tools.len());
    for tool in &tools {
        let agent = McpToolAgent::new(
            server_name,
            tool.clone(),
            endpoint.clone(),
            Arc::clone(&state.clients),
            Arc::clone(&state.cfg),
        );
        let name = agent.name().to_string();
        if let Some(router) = router {
            router.add(&name, agent.description(), agent.keywords());
        }
        registry.push_agent_boxed(Box::new(agent));
        agent_names.push(name);
    }
    if let Some(uid) = user_id {
        state
            .catalog
            .insert((uid, server_name.to_string()), Arc::new(tools));
    }
    Ok(Registration {
        server_name: server_name.to_string(),
        agent_names,
    })
}

/// Remove a per-user server's agents from the global registry, but
/// only when no other user still has the same server name registered
/// (catalog check). Also invalidates the cached client.
pub fn unregister_user_server(
    state: &McpState,
    user_id: Uuid,
    server_name: &str,
    router: Option<&Arc<ToolsRouter>>,
) {
    state.catalog.remove(&(user_id, server_name.to_string()));
    let still_owned = state.catalog.iter().any(|e| e.key().1 == server_name);
    if still_owned {
        return;
    }
    let prefix = format!(
        "mcp_{}_",
        nagent_agents::agents::mcp::sanitize_slug(server_name)
    );
    let mut registry = state.registry.clone();
    registry.remove_prefix(&prefix);
    if let Some(router) = router {
        router.remove_prefix(&prefix);
    }
    state
        .clients
        .invalidate(&format!("user:{user_id}:{server_name}"));
}

// ---------------------------------------------------------------------------
// Per-user server source (McpServerSource impl over nagent-db)
// ---------------------------------------------------------------------------

/// [`McpServerSource`] backed by the `mcp_servers` table. Installed
/// process-wide at boot (same pattern as the email wire impls).
pub struct DbMcpServerSource {
    db: nagent_db::Db,
}

impl std::fmt::Debug for DbMcpServerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbMcpServerSource")
            .field("db", &"<nagent_db::Db>")
            .finish()
    }
}

impl DbMcpServerSource {
    pub fn new(db: nagent_db::Db) -> Self {
        Self { db }
    }

    /// Install the process-wide source. Panics on double-install.
    pub fn install(db: nagent_db::Db) {
        set_mcp_server_source(Arc::new(Self::new(db)));
    }

    /// Whether a source is installed (used by tests).
    pub fn is_installed() -> bool {
        mcp_server_source().is_some()
    }
}

#[async_trait::async_trait]
impl McpServerSource for DbMcpServerSource {
    async fn server(&self, user_id: Uuid, name: &str) -> Result<Option<McpUserServer>, AgentError> {
        let row = self
            .db
            .admin()
            .mcp_servers
            .get(user_id, name)
            .await
            .map_err(|e| AgentError::AgentFailed(format!("mcp_servers lookup failed: {e}")))?;
        Ok(row.map(|r| {
            let tool_allowlist =
                serde_json::from_str::<Vec<String>>(&r.tool_allowlist).unwrap_or_default();
            McpUserServer {
                name: r.name,
                url: r.url,
                auth: match r.auth_kind.as_str() {
                    "bearer" => McpAuthKind::Bearer,
                    "oauth" => McpAuthKind::Oauth,
                    _ => McpAuthKind::None,
                },
                tool_allowlist,
                enabled: r.enabled,
            }
        }))
    }
}
