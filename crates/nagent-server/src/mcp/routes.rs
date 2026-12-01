//! `/v1/mcp/servers*` HTTP surface — per-user MCP server registry
//! (plan 1796030114001 phase 2).
//!
//! Routes (all on the auth-protected `/v1/*` envelope, CSRF-checked
//! on the mutating ones):
//!
//! - `GET    /v1/mcp/servers`               — list the caller's servers
//! - `POST   /v1/mcp/servers`               — register one (409 on duplicate name)
//! - `PUT    /v1/mcp/servers/:name`         — replace one (404 when absent)
//! - `DELETE /v1/mcp/servers/:name`         — delete one (204; also drops the vault token)
//! - `POST   /v1/mcp/servers/:name/probe`   — `initialize` + `tools/list` against the
//!   saved (or body-supplied) endpoint and returns the discovered tools; writes one
//!   `mcp_probe_<outcome>` audit row
//!
//! On create / update / probe the discovered tools are materialised
//! into the global agent registry as `mcp_<name>_<tool>` agents (and
//! the BM25 router), so the chat LLM can call them through the normal
//! tool loop + approval flow. On delete the agents are removed again
//! (only when no other user registered the same server name).
//!
//! The bearer token is accepted in the request body on create /
//! update / probe and stored encrypted in the credentials vault under
//! service `mcp_<name>`, field `access_token`. It is never returned
//! by any route and never written to an audit row (AGENTS.md §6).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use nagent_db::{NewAuthEvent, NewMcpServer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use nagent_agents::agents::mcp::McpEndpoint;
use nagent_agents::egress::{EgressClient, EgressConfig, EgressError};
use secrecy::ExposeSecret;

use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use crate::config::agents::is_valid_mcp_server_name;
use crate::mcp::{register_user_server, unregister_user_server, McpState};
use crate::AppState;

/// Max length of a server URL accepted on the wire.
const MAX_URL_BYTES: usize = nagent_db::mcp_servers::MAX_MCP_URL_BYTES;

/// JSON shape of one `mcp_servers` row as returned by the API (the
/// vault token is never included).
#[derive(Debug, Clone, Serialize)]
pub struct McpServerJson {
    pub name: String,
    pub url: String,
    pub auth: String,
    pub enabled: bool,
    pub tool_allowlist: Vec<String>,
    pub has_token: bool,
    pub created_at: String,
    pub updated_at: String,
}

fn row_to_json(row: &nagent_db::McpServerRow, has_token: bool) -> McpServerJson {
    McpServerJson {
        name: row.name.clone(),
        url: row.url.clone(),
        auth: row.auth_kind.clone(),
        enabled: row.enabled,
        tool_allowlist: serde_json::from_str(&row.tool_allowlist).unwrap_or_default(),
        has_token,
        created_at: row.created_at.to_rfc3339(),
        updated_at: row.updated_at.to_rfc3339(),
    }
}

/// Request body for `POST /v1/mcp/servers` and `PUT …/:name`.
#[derive(Debug, Clone, Deserialize)]
pub struct McpServerBody {
    pub name: String,
    pub url: String,
    /// `"none"` (default) or `"bearer"`.
    #[serde(default)]
    pub auth: String,
    /// Bearer token — stored encrypted in the vault when `auth =
    /// "bearer"`. Absent on edit = keep the stored token.
    #[serde(default)]
    pub token: Option<String>,
    /// When non-empty, only these MCP tools are registered.
    #[serde(default)]
    pub tool_allowlist: Vec<String>,
    /// Absent on create = `true` (MCP servers are active by default);
    /// absent on update = keep the stored value. A disabled server
    /// contributes zero agents — its tools are not registered and stay
    /// out of the LLM tool surface (toggle from the Settings → MCP tab).
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// A per-user server name must not collide — after slug sanitisation
/// — with an operator-level `[agents.mcp].servers[]` name or with
/// another of the caller's rows: both would produce the same
/// `mcp_<slug>_*` agent prefix, and `remove_prefix` on re-register
/// would wipe the other side's agents. `sanitize_slug("foo-bar") ==
/// sanitize_slug("foo_bar")`, so raw names differing only by `-`/`_`
/// collide too.
fn check_name_not_reserved(
    cfg: &nagent_agents::McpAgentConfig,
    rows: &[nagent_db::McpServerRow],
    exclude_name: &str,
    name: &str,
) -> Result<(), AuthError> {
    use nagent_agents::agents::mcp::sanitize_slug;
    let slug = sanitize_slug(name);
    if cfg.servers.iter().any(|s| sanitize_slug(&s.name) == slug) {
        return Err(AuthError::Conflict(format!(
            "`{name}` collides with an operator-level MCP server name — both register \
             `mcp_{slug}_*` agents; pick another name"
        )));
    }
    if let Some(other) = rows
        .iter()
        .find(|r| r.name != exclude_name && sanitize_slug(&r.name) == slug)
    {
        return Err(AuthError::Conflict(format!(
            "`{name}` collides with your existing server `{}` after slug sanitisation — \
             both register `mcp_{slug}_*` agents",
            other.name
        )));
    }
    Ok(())
}

/// Validate the wire body. Returns the repository request + the raw
/// token to store (if any). The URL is checked against the global
/// egress allowlist here so a save-time typo fails fast; the live
/// pre-flight happens again at every connect. `enabled` is resolved
/// by the caller (create defaults to false, update keeps the stored
/// value when the field is absent).
fn validate_body(
    body: &McpServerBody,
    enabled: bool,
) -> Result<(NewMcpServer, Option<String>), AuthError> {
    let name = body.name.trim();
    if !is_valid_mcp_server_name(name) {
        return Err(AuthError::BadRequest(
            "`name` must be a slug: 1-41 chars, starting with a lowercase letter or digit, \
             then lowercase letters, digits, `-` or `_` (it becomes the `mcp_<name>_…` tool prefix)"
                .into(),
        ));
    }
    let url = body.url.trim();
    if url.is_empty() || url.len() > MAX_URL_BYTES {
        return Err(AuthError::BadRequest(format!(
            "`url` must be 1-{MAX_URL_BYTES} bytes"
        )));
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(AuthError::BadRequest(
            "`url` must be an http:// or https:// streamable-HTTP endpoint".into(),
        ));
    }
    let auth = match body.auth.as_str() {
        "" | "none" => "none".to_string(),
        "bearer" => "bearer".to_string(),
        "oauth" => "oauth".to_string(),
        other => {
            return Err(AuthError::BadRequest(format!(
                "`auth` must be \"none\", \"bearer\" or \"oauth\", got {other:?}"
            )))
        }
    };
    if let Some(t) = &body.token {
        if t.trim().is_empty() || t.len() > 4096 {
            return Err(AuthError::BadRequest(
                "`token` must be 1-4096 bytes when present".into(),
            ));
        }
    }
    if body.tool_allowlist.len() > 256 {
        return Err(AuthError::BadRequest(
            "`tool_allowlist` may list at most 256 tools".into(),
        ));
    }
    let tool_allowlist = serde_json::to_string(&body.tool_allowlist)
        .map_err(|e| AuthError::Internal(format!("tool_allowlist encode: {e}")))?;
    Ok((
        NewMcpServer {
            name: name.to_string(),
            url: url.to_string(),
            auth_kind: auth,
            enabled,
            tool_allowlist,
        },
        body.token.clone(),
    ))
}

/// Validate the endpoint URL against the egress policy (async
/// pre-flight: scheme + DNS + IP blocklist + hostname allowlist).
async fn validate_url(url: &str, cfg: &nagent_agents::McpAgentConfig) -> Result<(), AuthError> {
    let egress = EgressClient::from_shared_client(
        reqwest::Client::new(),
        EgressConfig {
            timeout_ms: cfg.connect_timeout_ms,
            allow_public: cfg.allow_public,
            allowlist: cfg.allowlist.clone(),
            max_bytes: cfg.max_schema_bytes.max(1024),
            user_agent: "nagent-mcp".to_string(),
        },
    );
    egress.validate(url).await.map_err(|e| {
        // Host-based, not IP-based: the fix for a public-IP refusal is
        // an allowlist entry for the host (or allow_public = true), so
        // say so explicitly instead of leaving the operator guessing.
        let hint = match &e {
            EgressError::DisallowedAddress { host, .. } => format!(
                " — add `{host}` to `[agents.mcp].allowlist` (env `MCP_ALLOWLIST`) \
                 or set `allow_public = true` (`MCP_ALLOW_PUBLIC`) to permit public IPs"
            ),
            EgressError::NotInAllowlist { .. } => {
                " — add the host to `[agents.mcp].allowlist` (env `MCP_ALLOWLIST`)".to_string()
            }
            _ => String::new(),
        };
        AuthError::BadRequest(format!(
            "MCP endpoint URL refused by the egress policy: {e}{hint}"
        ))
    })?;
    Ok(())
}

/// Extract the `McpState` from `AppState` (feature-gated field).
fn mcp_state(state: &Arc<AppState>) -> Result<McpState, AuthError> {
    state
        .mcp
        .clone()
        .ok_or_else(|| AuthError::Internal("mcp subsystem not enabled (mcp-agent feature)".into()))
}

/// The BM25 router, when the LLM proxy is enabled.
fn router_of(state: &Arc<AppState>) -> Option<Arc<nagent_agents::tools_router::ToolsRouter>> {
    state.llm.as_ref().and_then(|l| l.tools_router.clone())
}

/// Store (or clear) the bearer token in the vault under
/// `mcp_<name>` / `access_token`. `None` token = leave the stored
/// row untouched.
async fn store_token(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    server_name: &str,
    token: Option<&str>,
) -> Result<(), AuthError> {
    let Some(token) = token else {
        return Ok(());
    };
    let auth = state.auth.as_ref().ok_or(AuthError::Internal(
        "/v1/mcp/servers mounted without an auth backend".into(),
    ))?;
    let Some(key) = auth.credentials_key.as_ref() else {
        return Err(AuthError::Internal(
            "no credentials key configured; cannot store the MCP token".into(),
        ));
    };
    let sealed = crate::credentials::crypto::encrypt(key, token.trim())
        .map_err(|e| AuthError::Internal(format!("encrypt mcp token failed: {e}")))?;
    let service = format!("mcp_{server_name}");
    auth.store
        .for_user(user_id)
        .credentials()
        .upsert(
            &service,
            &[("access_token".to_string(), sealed.nonce, sealed.ciphertext)],
        )
        .await
        .map_err(AuthError::from)?;
    Ok(())
}

/// Whether the vault already holds a token for `mcp_<name>`.
async fn has_token(state: &Arc<AppState>, user_id: uuid::Uuid, server_name: &str) -> bool {
    let Some(auth) = state.auth.as_ref() else {
        return false;
    };
    auth.store
        .for_user(user_id)
        .credentials()
        .fetch(&format!("mcp_{server_name}"), "access_token")
        .await
        .ok()
        .flatten()
        .is_some()
}

/// Drop the vault token for `mcp_<name>`.
async fn drop_token(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    server_name: &str,
) -> Result<(), AuthError> {
    let Some(auth) = state.auth.as_ref() else {
        return Ok(());
    };
    auth.store
        .for_user(user_id)
        .credentials()
        .delete_fields(&format!("mcp_{server_name}"), &["access_token".to_string()])
        .await
        .map_err(AuthError::from)?;
    Ok(())
}

/// Resolve the saved bearer token (vault) for a server.
async fn saved_token(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    server_name: &str,
) -> Result<Option<secrecy::SecretString>, AuthError> {
    let Some(auth) = state.auth.as_ref() else {
        return Ok(None);
    };
    let Some(resolver) = auth.credential_resolver.as_ref() else {
        return Ok(None);
    };
    // `CredentialResolver::get_raw` is the server-side read path (the
    // `SecretSource` adapter wraps it for the agents crate).
    Ok(resolver
        .get_raw(user_id, &format!("mcp_{server_name}"), "access_token")
        .await
        .ok()
        .flatten())
}

/// Write one `mcp_probe_<outcome>` audit row (never carries the token).
fn probe_audit(state: &Arc<AppState>, user_id: uuid::Uuid, server_name: &str, outcome: &str) {
    if let Some(auth) = state.auth.as_ref() {
        auth.store.admin().events.record(NewAuthEvent {
            user_id: Some(user_id),
            kind: format!("mcp_probe_{outcome}"),
            provider: "mcp".to_string(),
            ip: None,
            user_agent: None,
            target_service: Some(format!("mcp_{server_name}")),
        });
    }
}

/// `GET /v1/mcp/servers` — list the caller's registered servers.
pub async fn list_servers(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let auth = state.auth.as_ref().ok_or(AuthError::Internal(
        "/v1/mcp/servers mounted without an auth backend".into(),
    ))?;
    let rows = auth
        .store
        .for_user(user.id)
        .mcp_servers()
        .list()
        .await
        .map_err(AuthError::from)?;
    let mut data = Vec::with_capacity(rows.len());
    for row in &rows {
        let has_token = has_token(&state, user.id, &row.name).await;
        data.push(json!(row_to_json(row, has_token)));
    }
    Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
}

/// `POST /v1/mcp/servers` — register one server. CSRF-protected.
/// `409` on duplicate name. The response includes the tools
/// discovered at registration time (`tools`, possibly empty when the
/// server was unreachable — the row is still saved).
pub async fn create_server(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Json(body): Json<McpServerBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let mcp = mcp_state(&state)?;
    // Per-user servers are active by default: `enabled` absent → true.
    let (req, token) = validate_body(&body, body.enabled.unwrap_or(true))?;
    validate_url(&req.url, &mcp.cfg).await?;
    if req.auth_kind == "bearer" && token.is_none() && !has_token(&state, user.id, &req.name).await
    {
        return Err(AuthError::BadRequest(
            "`auth = \"bearer\"` requires a `token` on create (or a previously saved one)".into(),
        ));
    }
    // `auth = "oauth"` needs no token up front — the browser round-trip
    // at `/api/auth/mcp/:name/start` populates the vault.
    let auth = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?;
    let scoped = auth.store.for_user(user.id).mcp_servers();
    let rows = scoped.list().await.map_err(AuthError::from)?;
    check_name_not_reserved(&mcp.cfg, &rows, "", &req.name)?;
    if scoped.count().await.map_err(AuthError::from)? >= mcp.cfg.max_servers_per_user as i64 {
        return Err(AuthError::BadRequest(format!(
            "at most {} MCP servers per user (MCP_MAX_SERVERS_PER_USER)",
            mcp.cfg.max_servers_per_user
        )));
    }
    let row = scoped.create(req.clone()).await.map_err(AuthError::from)?;
    store_token(&state, user.id, &row.name, token.as_deref()).await?;

    // Best-effort tool discovery → registry agents. Skipped entirely
    // for a disabled server: no network call, zero agents, `tools: []`.
    let mut tools: Vec<Value> = Vec::new();
    let mut discovery_error: Option<String> = None;
    if row.enabled {
        // OAuth-aware registration: refresh an expired vault token
        // before `initialize` (plus one reactive retry on AuthRequired)
        // so CRUD behaves like the boot / lazy paths.
        let reg = match auth.credentials_key.as_ref() {
            Some(key) => {
                register_user_server(
                    &mcp,
                    &auth.store,
                    key,
                    user.id,
                    &row,
                    router_of(&state).as_ref(),
                )
                .await
            }
            None => {
                let saved = saved_token(&state, user.id, &row.name).await?;
                crate::mcp::register_with_endpoint(
                    &mcp,
                    Some(user.id),
                    &row.name,
                    &row.url,
                    saved,
                    &mcp.cfg.allowlist.clone(),
                    &row_tool_allowlist(&row),
                    McpEndpoint::User {
                        server_name: row.name.clone(),
                    },
                    router_of(&state).as_ref(),
                )
                .await
            }
        };
        match reg {
            Ok(reg) => {
                tools = reg.agent_names.iter().map(|n| json!(n)).collect();
                probe_audit(&state, user.id, &row.name, "ok");
            }
            Err(e) => {
                discovery_error = Some(e.to_string());
                probe_audit(&state, user.id, &row.name, "fail");
            }
        }
    }
    let has_token = has_token(&state, user.id, &row.name).await;
    let mut payload = json!(row_to_json(&row, has_token));
    payload["tools"] = json!(tools);
    if let Some(err) = discovery_error {
        payload["discovery_error"] = json!(err);
    }
    // For OAuth servers, hand the UI the start URL so "Add server"
    // can immediately redirect the browser to the authorization
    // endpoint (the seamless one-click flow).
    if row.auth_kind == "oauth" {
        payload["oauth_start_url"] = json!(format!("/api/auth/mcp/{}/start", row.name));
    }
    Ok((StatusCode::CREATED, Json(payload)).into_response())
}

fn row_tool_allowlist(row: &nagent_db::McpServerRow) -> Vec<String> {
    serde_json::from_str(&row.tool_allowlist).unwrap_or_default()
}

/// `PUT /v1/mcp/servers/:name` — replace one server (rename allowed).
/// CSRF-protected. `404` when absent or foreign-owned, `409` on name
/// collision.
pub async fn update_server(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<String>,
    Json(body): Json<McpServerBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let mcp = mcp_state(&state)?;
    let old_name = path.trim().to_string();
    if old_name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let auth = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?;
    let scoped = auth.store.for_user(user.id).mcp_servers();
    // `enabled` absent on update = keep the stored value.
    let existing = scoped
        .get(&old_name)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let (req, token) = validate_body(&body, body.enabled.unwrap_or(existing.enabled))?;
    let rows = scoped.list().await.map_err(AuthError::from)?;
    check_name_not_reserved(&mcp.cfg, &rows, &old_name, &req.name)?;
    validate_url(&req.url, &mcp.cfg).await?;
    let updated = scoped
        .update(&old_name, req.clone())
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    // Rename: move the vault token to the new service name.
    if updated.name != old_name {
        if let Ok(Some(old_tok)) = saved_token(&state, user.id, &old_name).await {
            let sealed = crate::credentials::crypto::encrypt(
                auth.credentials_key
                    .as_ref()
                    .ok_or(AuthError::Internal("no credentials key".into()))?,
                old_tok.expose_secret(),
            )
            .map_err(|e| AuthError::Internal(format!("re-encrypt mcp token: {e}")))?;
            let new_service = format!("mcp_{}", updated.name);
            auth.store
                .for_user(user.id)
                .credentials()
                .upsert(
                    &new_service,
                    &[("access_token".to_string(), sealed.nonce, sealed.ciphertext)],
                )
                .await
                .map_err(AuthError::from)?;
            drop_token(&state, user.id, &old_name).await?;
        }
    }
    if token.is_some() {
        store_token(&state, user.id, &updated.name, token.as_deref()).await?;
    }
    // Re-register tools under the (possibly new) name — unless the
    // server is (or becomes) disabled, in which case it contributes
    // zero agents.
    unregister_user_server(&mcp, user.id, &old_name, router_of(&state).as_ref());
    let mut discovery_error: Option<String> = None;
    let mut tools = Vec::new();
    if updated.enabled {
        // OAuth-aware registration (same refresh-before-initialize as
        // the boot / lazy paths) — see create_server.
        let reg = match auth.credentials_key.as_ref() {
            Some(key) => {
                register_user_server(
                    &mcp,
                    &auth.store,
                    key,
                    user.id,
                    &updated,
                    router_of(&state).as_ref(),
                )
                .await
            }
            None => {
                let saved = saved_token(&state, user.id, &updated.name).await?;
                crate::mcp::register_with_endpoint(
                    &mcp,
                    Some(user.id),
                    &updated.name,
                    &updated.url,
                    saved,
                    &mcp.cfg.allowlist.clone(),
                    &row_tool_allowlist(&updated),
                    McpEndpoint::User {
                        server_name: updated.name.clone(),
                    },
                    router_of(&state).as_ref(),
                )
                .await
            }
        };
        match reg {
            Ok(reg) => tools = reg.agent_names,
            Err(e) => discovery_error = Some(e.to_string()),
        }
    }
    let has_token = has_token(&state, user.id, &updated.name).await;
    let mut payload = json!(row_to_json(&updated, has_token));
    payload["tools"] = json!(tools);
    if let Some(err) = discovery_error {
        payload["discovery_error"] = json!(err);
    }
    Ok(Json(payload).into_response())
}

/// `DELETE /v1/mcp/servers/:name` — delete one server + its vault
/// token + its `mcp_<name>_*` agents. CSRF-protected. `204` on
/// success, `404` when absent or foreign-owned.
pub async fn delete_server(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<String>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let mcp = mcp_state(&state)?;
    let name = path.trim().to_string();
    if name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let auth = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?;
    let affected = auth
        .store
        .for_user(user.id)
        .mcp_servers()
        .delete(&name)
        .await
        .map_err(AuthError::from)?;
    if affected == 0 {
        return Err(AuthError::NotFound);
    }
    drop_token(&state, user.id, &name).await?;
    unregister_user_server(&mcp, user.id, &name, router_of(&state).as_ref());
    Ok((StatusCode::NO_CONTENT, "").into_response())
}

/// Request body for the probe: optional overrides for url / token
/// (when omitted the saved row / vault token are used).
#[derive(Debug, Clone, Deserialize)]
pub struct ProbeBody {
    pub url: Option<String>,
    pub token: Option<String>,
}

/// `POST /v1/mcp/servers/:name/probe` — run `initialize` +
/// `tools/list` against the endpoint and return the discovered tools.
/// Read-only (nothing is persisted); audit row `mcp_probe_ok` /
/// `mcp_probe_fail`. CSRF-protected.
pub async fn probe_server(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: axum::http::HeaderMap,
    Path(path): Path<String>,
    Json(body): Json<ProbeBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let mcp = mcp_state(&state)?;
    let name = path.trim().to_string();
    if name.is_empty() {
        return Err(AuthError::BadRequest("`name` must not be empty".into()));
    }
    let auth = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?;
    let row = auth
        .store
        .for_user(user.id)
        .mcp_servers()
        .get(&name)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    let url = body.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let url = match url {
        Some(u) => {
            validate_url(u, &mcp.cfg).await?;
            u.to_string()
        }
        None => {
            validate_url(&row.url, &mcp.cfg).await?;
            row.url.clone()
        }
    };
    let token = match &body.token {
        Some(t) => Some(secrecy::SecretString::from(t.trim().to_string())),
        None => saved_token(&state, user.id, &name).await?,
    };
    let cache_key = format!("probe:{}:{}", user.id, name);
    let cfg = Arc::clone(&mcp.cfg);
    let url_clone = url.clone();
    let token_clone = token.clone();
    let allowlist = mcp.cfg.allowlist.clone();
    let client = mcp
        .clients
        .get_or_build(&cache_key, move || {
            let url = url_clone.clone();
            let token = token_clone.clone();
            let allowlist = allowlist.clone();
            Box::pin(async move {
                nagent_agents::agents::mcp::McpClient::connect(
                    nagent_agents::agents::mcp::McpConnectParams::from_config(
                        &cfg,
                        &url,
                        token,
                        allowlist,
                        "nagent-mcp-probe",
                    ),
                )
                .await
            })
        })
        .await;
    let result = match client {
        Ok(client) => match client.list_tools().await {
            Ok(tools) => {
                probe_audit(&state, user.id, &name, "ok");
                let allow = row_tool_allowlist(&row);
                let tools: Vec<Value> = tools
                    .iter()
                    .filter(|t| allow.is_empty() || allow.iter().any(|a| a == &t.name))
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "read_only": t.read_only,
                            "destructive": t.destructive,
                            "open_world": t.open_world,
                        })
                    })
                    .collect();
                Ok(Json(json!({
                    "server": name,
                    "url": url,
                    "tools": tools,
                    "count": tools.len(),
                }))
                .into_response())
            }
            Err(e) => {
                probe_audit(&state, user.id, &name, "fail");
                Err(AuthError::BadRequest(format!(
                    "MCP probe failed for `{name}`: {e}"
                )))
            }
        },
        Err(e) => {
            probe_audit(&state, user.id, &name, "fail");
            Err(AuthError::BadRequest(format!(
                "MCP probe failed for `{name}`: {e}"
            )))
        }
    };
    mcp.clients.invalidate(&cache_key);
    result
}

/// Build the `/v1/mcp/servers*` router. Mounted on the protected
/// subtree by [`crate::http::build_router`].
pub fn build_mcp_router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/mcp/servers", get(list_servers).post(create_server))
        .route(
            "/v1/mcp/servers/:name",
            axum::routing::put(update_server).delete(delete_server),
        )
        .route("/v1/mcp/servers/:name/probe", post(probe_server))
}
