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
use secrecy::ExposeSecret;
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
    /// Last lazy re-registration attempt per `(user_id, server_name)`.
    /// An unreachable endpoint must not be probed on every chat
    /// message, so failures are retried at most once per
    /// [`LAZY_RETRY_COOLDOWN`].
    pub retry_cooldown: Arc<DashMap<(Uuid, String), std::time::Instant>>,
    /// OAuth dance state for per-user servers (`/api/auth/mcp/...`),
    /// attached at boot when the auth backend + credentials key exist.
    pub oauth: Option<Arc<oauth::McpOAuthState>>,
}

/// Minimum delay between two lazy re-registration attempts for the
/// same `(user, server)` pair — see
/// [`ensure_user_servers_registered`].
pub const LAZY_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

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
        retry_cooldown: Arc::new(DashMap::new()),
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

/// Read the vault `access_token` for `mcp_<name>` of one user — the
/// boot-time equivalent of the CRUD routes' `saved_token` (which goes
/// through `AppState`, not yet built at boot). `None` when absent or
/// undecryptable; the token never leaves this function as a log/error.
async fn read_vault_access_token(
    store: &nagent_db::Db,
    key: &crate::credentials::key::CredentialsKey,
    user_id: Uuid,
    server_name: &str,
) -> Option<secrecy::SecretString> {
    read_vault_field(store, key, user_id, server_name, "access_token").await
}

/// Read one decrypted field of the `mcp_<name>` vault service.
/// `None` when absent or undecryptable; the value never leaves the
/// callers as a log / error string (AGENTS.md §6).
async fn read_vault_field(
    store: &nagent_db::Db,
    key: &crate::credentials::key::CredentialsKey,
    user_id: Uuid,
    server_name: &str,
    field: &str,
) -> Option<secrecy::SecretString> {
    let row = store
        .for_user(user_id)
        .credentials()
        .fetch(&format!("mcp_{server_name}"), field)
        .await
        .ok()
        .flatten()?;
    // Same row → EncryptedSecret conversion as
    // `CredentialResolver::get_raw`.
    let sealed = crate::credentials::EncryptedSecret {
        nonce: row.nonce,
        ciphertext: row.ciphertext,
    };
    crate::credentials::crypto::decrypt(key, &sealed).ok()
}

/// Server-side twin of the agents crate's `force_refresh_oauth`
/// (`nagent-agents/src/agents/mcp/agent.rs`, which runs at invoke time
/// through `UserContext`). Registration opens a FRESH connection, so an
/// expired vault token makes `initialize` fail with `AuthRequired`
/// even though the cached probe client still works — that mismatch is
/// exactly the "list tools works, chat registration fails" symptom.
///
/// Performs one `grant_type=refresh_token` round-trip against the
/// stored `oauth_token_endpoint` (egress-validated like the agent
/// path), persists the rotated `access_token` / `refresh_token` /
/// `token_expires_at` back into the vault, and returns the new access
/// token. `Ok(None)` when no refresh token / token endpoint is stored
/// (bearer servers, or an OAuth server that never issued one).
async fn refresh_oauth_access_token(
    store: &nagent_db::Db,
    key: &crate::credentials::key::CredentialsKey,
    user_id: Uuid,
    server_name: &str,
    server_url: &str,
    cfg: &nagent_agents::McpAgentConfig,
) -> Result<Option<secrecy::SecretString>, AgentError> {
    let refresh_token =
        match read_vault_field(store, key, user_id, server_name, "refresh_token").await {
            Some(t) if !t.expose_secret().is_empty() => t,
            _ => return Ok(None),
        };
    let token_endpoint =
        match read_vault_field(store, key, user_id, server_name, "oauth_token_endpoint").await {
            Some(t) if !t.expose_secret().is_empty() => t,
            _ => return Ok(None),
        };
    let client_id = read_vault_field(store, key, user_id, server_name, "oauth_client_id").await;
    let client_secret =
        read_vault_field(store, key, user_id, server_name, "oauth_client_secret").await;

    // The transport itself (egress validation of the token endpoint,
    // form POST, Basic auth for confidential clients, response parsing,
    // expiry computation) lives ONCE in the agents crate —
    // `nagent_agents::agents::mcp::oauth::refresh_oauth_tokens` — shared
    // with the invoke-time `force_refresh_oauth`. Only the persistence
    // differs: here the rotated tokens go straight back into the vault
    // (registration happens before any `UserContext` exists).
    let rotated = nagent_agents::agents::mcp::refresh_oauth_tokens(
        &refresh_token,
        token_endpoint.expose_secret(),
        client_id.as_ref(),
        client_secret.as_ref(),
        server_url,
        cfg,
    )
    .await?;

    // Persist the rotated tokens (vault write — the token itself never
    // appears in any log / error / audit row).
    let service = format!("mcp_{server_name}");
    let mut rows: Vec<(String, Vec<u8>, Vec<u8>)> = Vec::new();
    let seal = |plain: &str| -> Result<crate::credentials::EncryptedSecret, AgentError> {
        crate::credentials::crypto::encrypt(key, plain)
            .map_err(|e| AgentError::AgentFailed(format!("mcp oauth: encrypt rotated token: {e}")))
    };
    let sealed_access = seal(rotated.access_token.expose_secret())?;
    rows.push((
        "access_token".to_string(),
        sealed_access.nonce,
        sealed_access.ciphertext,
    ));
    if let Some(rt) = &rotated.refresh_token {
        let sealed = seal(rt.expose_secret())?;
        rows.push(("refresh_token".to_string(), sealed.nonce, sealed.ciphertext));
    }
    let sealed_exp = seal(
        &rotated
            .expires_at
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )?;
    rows.push((
        "token_expires_at".to_string(),
        sealed_exp.nonce,
        sealed_exp.ciphertext,
    ));
    store
        .for_user(user_id)
        .credentials()
        .upsert(&service, &rows)
        .await
        .map_err(|e| AgentError::AgentFailed(format!("mcp oauth: vault write failed: {e}")))?;
    Ok(Some(rotated.access_token))
}

/// Does a registration error look like an auth rejection from the
/// MCP server (expired / revoked access token)?
fn is_auth_error(e: &AgentError) -> bool {
    let s = e.to_string();
    s.contains("Auth required")
        || s.contains("AuthRequired")
        || s.contains("invalid_token")
        || s.contains("401")
}

/// Resolve the token to use for a registration attempt: for
/// `auth_kind = "oauth"` rows, proactively refresh when the stored
/// `token_expires_at` is within 60 s (or already passed) and a refresh
/// token exists; otherwise return the stored token untouched.
async fn resolve_registration_token(
    store: &nagent_db::Db,
    key: &crate::credentials::key::CredentialsKey,
    user_id: Uuid,
    row: &nagent_db::McpServerRow,
    cfg: &nagent_agents::McpAgentConfig,
) -> Result<Option<secrecy::SecretString>, AgentError> {
    let token = read_vault_access_token(store, key, user_id, &row.name).await;
    if row.auth_kind != "oauth" {
        return Ok(token);
    }
    // Same expiry rule as the invoke-time path in `McpToolAgent`
    // (`token_expires_within`, 60 s skew) — one shared definition.
    let expired = match read_vault_field(store, key, user_id, &row.name, "token_expires_at").await {
        Some(v) => nagent_agents::agents::mcp::token_expires_within(v.expose_secret(), 60),
        None => false,
    };
    if expired {
        if let Some(t) =
            refresh_oauth_access_token(store, key, user_id, &row.name, &row.url, cfg).await?
        {
            return Ok(Some(t));
        }
    }
    Ok(token)
}

/// Register one per-user server row with OAuth-aware token handling:
/// proactive refresh on expiry, then — if `initialize` still fails
/// with an auth error — one forced refresh and a single retry. Used at
/// boot, by the lazy chat-time re-registration, and by the CRUD routes,
/// so all three paths behave identically when the vault token has
/// expired (the invoke-time refresh in `McpToolAgent` only helps once
/// the agents exist; registration is what creates them).
pub async fn register_user_server(
    state: &McpState,
    store: &nagent_db::Db,
    key: &Arc<crate::credentials::key::CredentialsKey>,
    user_id: Uuid,
    row: &nagent_db::McpServerRow,
    router: Option<&Arc<ToolsRouter>>,
) -> Result<Registration, AgentError> {
    let allow: Vec<String> = serde_json::from_str(&row.tool_allowlist).unwrap_or_default();
    let mut token = resolve_registration_token(store, key, user_id, row, &state.cfg).await?;
    let mut retried = false;
    loop {
        let result = register_with_endpoint(
            state,
            Some(user_id),
            &row.name,
            &row.url,
            token.clone(),
            &state.cfg.allowlist.clone(),
            &allow,
            McpEndpoint::User {
                server_name: row.name.clone(),
            },
            router,
        )
        .await;
        match result {
            Ok(reg) => return Ok(reg),
            Err(e) if !retried && row.auth_kind == "oauth" && is_auth_error(&e) => {
                retried = true;
                match refresh_oauth_access_token(
                    store, key, user_id, &row.name, &row.url, &state.cfg,
                )
                .await?
                {
                    Some(t) => token = Some(t),
                    None => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Boot-time re-registration of every **enabled** per-user MCP server
/// (all `mcp_servers` rows). Without this, a restart silently drops
/// every per-user `mcp_*` agent: the rows and the UI list survive,
/// but the registry and the BM25 router are rebuilt without them, so
/// the LLM calling a remembered `mcp_*` name gets `unknown agent`.
/// Called from `app::build_app` right after
/// [`register_operator_servers`] and before the router is built, so
/// `ToolsRouter::from_registry` indexes the re-registered agents.
/// Concurrent per row, bounded by the connect timeout, best-effort:
/// an unreachable endpoint or a missing/undecryptable token logs a
/// `warn` and contributes zero agents (same posture as operator
/// servers). The router is intentionally NOT passed here — the boot
/// router is built from the registry afterwards.
pub async fn register_user_servers_at_boot(
    state: &McpState,
    store: &nagent_db::Db,
    key: &Arc<crate::credentials::key::CredentialsKey>,
) {
    let rows = match store.admin().mcp_servers.list_all().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "mcp: mcp_servers.list_all failed at boot");
            return;
        }
    };
    let mut handles = Vec::new();
    for (user_id, row) in rows.into_iter().filter(|(_, r)| r.enabled) {
        let state = state.clone();
        let store = store.clone();
        let key = Arc::clone(key);
        handles.push(tokio::spawn(async move {
            let server_name = row.name.clone();
            // OAuth-aware registration: refresh an expired vault token
            // before `initialize` (and once reactively on AuthRequired).
            // No router here — the BM25 router is built after this
            // boot pass and indexes the registered agents then.
            match register_user_server(&state, &store, &key, user_id, &row, None).await {
                Ok(reg) => tracing::info!(
                    user_id = %user_id,
                    server = %reg.server_name,
                    tools = ?reg.agent_names,
                    "mcp: per-user server re-registered at boot"
                ),
                Err(e) => tracing::warn!(
                    user_id = %user_id,
                    server = %server_name,
                    error = %e,
                    "mcp: per-user server skipped at boot (unreachable or policy-refused); \
                     it is retried lazily on chat requests (ensure_user_servers_registered)"
                ),
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

/// Request-time lazy re-registration of the user's enabled per-user
/// MCP servers. Boot registration skips unreachable servers with a
/// `warn` and previously only retried on the next CRUD call — which
/// meant their `mcp_<name>_*` agents stayed absent from the registry
/// (and from `search_tools` / the BM25 router) for the whole session,
/// the exact "router isn't surfacing the Shortcut tools" loop. Called
/// once per chat-completions request before the tool loop starts:
/// only enabled rows with no catalog entry (no registered agents)
/// whose [`LAZY_RETRY_COOLDOWN`] has elapsed are probed. On success
/// the agents land in the registry + router immediately, so the
/// current round's `search_tools` and pre-selection see them.
pub async fn ensure_user_servers_registered(
    state: &McpState,
    store: &nagent_db::Db,
    key: &Arc<crate::credentials::key::CredentialsKey>,
    user_id: Uuid,
    router: Option<&Arc<ToolsRouter>>,
) {
    let rows = match store.admin().mcp_servers.list(user_id).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, user_id = %user_id, "mcp: lazy re-registration list failed");
            return;
        }
    };
    for row in rows.into_iter().filter(|r| r.enabled) {
        // Catalog entry present = agents registered; nothing to do.
        if state.catalog.contains_key(&(user_id, row.name.clone())) {
            continue;
        }
        let cooldown_key = (user_id, row.name.clone());
        if let Some(last) = state.retry_cooldown.get(&cooldown_key) {
            if last.elapsed() < LAZY_RETRY_COOLDOWN {
                continue;
            }
        }
        let server_name = row.name.clone();
        state
            .retry_cooldown
            .insert(cooldown_key, std::time::Instant::now());
        match register_user_server(state, store, key, user_id, &row, router).await {
            Ok(reg) => {
                state.retry_cooldown.remove(&(user_id, server_name.clone()));
                tracing::info!(
                    user_id = %user_id,
                    server = %reg.server_name,
                    tools = ?reg.agent_names,
                    "mcp: per-user server lazily registered on chat request"
                );
            }
            Err(e) => tracing::warn!(
                user_id = %user_id,
                server = %server_name,
                error = %e,
                "mcp: lazy re-registration failed; will retry after cooldown"
            ),
        }
    }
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
        // Collision guard: our own `mcp_<slug>_` prefix was removed
        // just above, so a name still present in the registry belongs
        // to another server — an operator-level one, or a different
        // per-user slug whose prefix overlaps after sanitisation
        // (including two remote tools whose names collapse to the
        // same slug, e.g. `run!` / `run?`, or the 96-char name
        // truncation). First registration wins; skip + warn instead
        // of pushing a shadowed duplicate (`AgentRegistry::get`
        // would keep returning the first one, making this tool
        // unreachable).
        if registry.get(&name).is_some() {
            tracing::warn!(
                server = %server_name,
                tool = %tool.name,
                agent = %name,
                "mcp: agent name already registered by another server; skipping to avoid shadowing"
            );
            continue;
        }
        if let Some(router) = router {
            router.add(
                &name,
                agent.description(),
                agent.keywords(),
                agent.parameters_schema(),
            );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_error_detection_matches_rmcp_authrequired() {
        // The exact shape rmcp produces when the access token is
        // expired/invalid at `initialize` time (seen in production
        // logs): the lazy re-registration failed with this while the
        // cached probe client kept working.
        let e = AgentError::AgentFailed(
            "agent failed: mcp initialize failed for https://mcp.shortcut.com/mcp: \
             Send message error Transport error: Auth required, when send initialize request"
                .to_string(),
        );
        assert!(is_auth_error(&e));
        assert!(is_auth_error(&AgentError::AgentFailed(
            "Bearer error=\"invalid_token\"".to_string()
        )));
        assert!(is_auth_error(&AgentError::AgentFailed(
            "HTTP 401 from server".to_string()
        )));
        // Non-auth failures must NOT trigger the refresh retry.
        assert!(!is_auth_error(&AgentError::AgentFailed(
            "connection refused".to_string()
        )));
        assert!(!is_auth_error(&AgentError::AgentFailed(
            "egress: host refused by allowlist".to_string()
        )));
    }
}
