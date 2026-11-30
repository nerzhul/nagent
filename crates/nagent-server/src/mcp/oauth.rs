//! Per-user OAuth 2.1 dance for MCP servers (plan 1796030114001,
//! phase 2b — the "connect like the Shortcut blog" flow).
//!
//! MCP servers that require auth advertise it through RFC 9728
//! Protected Resource Metadata. The flow, all server-side:
//!
//! 1. `GET /api/auth/mcp/:name/start` (RequireAuth) — fetch the
//!    resource's `/.well-known/oauth-protected-resource` to find its
//!    authorization server, fetch the AS metadata
//!    (`/.well-known/oauth-authorization-server`), register a client
//!    dynamically (RFC 7591) when the AS offers a
//!    `registration_endpoint` (the client_id is cached in the vault
//!    so re-connects do not re-register), mint a PKCE S256 pair +
//!    state, and 302 the browser to the authorization endpoint with
//!    `resource` = the MCP URL (RFC 8707 audience binding).
//! 2. `GET /api/auth/mcp/callback?code&state` — verify the state
//!    round-trip and bind it to the calling user (same check as the
//!    X/Shortcut flows), exchange the code at the token endpoint,
//!    store `access_token` / `refresh_token` / `token_expires_at` /
//!    `oauth_*` endpoints in the vault under `mcp_<name>`, flip the
//!    row's `auth_kind` to `"oauth"`, re-register the discovered
//!    tools, and redirect back to `/?mcp_connected=<name>`.
//!
//! Token refresh happens in the agent itself
//! (`McpToolAgent` proactive expiry check + reactive 401 retry —
//! same locked pattern as `x_timeline`).
//!
//! Every discovered URL (PRM, AS metadata, authorization / token /
//! registration endpoints) passes `EgressClient::validate` with the
//! global `[agents.mcp].allowlist` plus the resource server's own
//! host — fail-closed, same posture as the rest of the egress
//! surface. Secrets (client_secret, tokens) travel only in POST
//! bodies / `Authorization` headers — never in URLs, logs, error
//! strings, or audit rows (AGENTS.md §6).

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Extension;
use secrecy::ExposeSecret;
use serde::Deserialize;

use nagent_agents::agents::mcp::{build_http_client, McpEndpoint};
use nagent_agents::McpAgentConfig;
use nagent_db::NewAuthEvent;

use crate::auth::error::AuthError;
use crate::auth::session::AuthUser;
use crate::credentials::crypto::encrypt as vault_encrypt;
use crate::credentials::key::CredentialsKey;
use crate::mcp::{register_with_endpoint, McpState};
use crate::oauth::pkce::PkcePair;
use crate::oauth::StateStore;
use crate::AppState;

/// Callback path registered at the AS during dynamic client
/// registration. The server name travels in the `state`, not in the
/// URL, so one redirect URI serves every MCP server.
pub const MCP_OAUTH_CALLBACK_PATH: &str = "/api/auth/mcp/callback";

/// State for the MCP OAuth flow, attached to [`McpState::oauth`].
#[derive(Clone)]
pub struct McpOAuthState {
    pub state: StateStore,
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub public_url: String,
    pub cfg: Arc<McpAgentConfig>,
}

impl std::fmt::Debug for McpOAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpOAuthState")
            .field("store", &"<nagent_db::Db>")
            .field("public_url", &self.public_url)
            .finish()
    }
}

impl McpOAuthState {
    pub fn new(
        store: nagent_db::Db,
        key: Arc<CredentialsKey>,
        public_url: String,
        cfg: Arc<McpAgentConfig>,
    ) -> Self {
        Self {
            state: StateStore::new(),
            store,
            key,
            public_url,
            cfg,
        }
    }

    pub fn callback_url(&self) -> String {
        callback_url(&self.public_url)
    }

    /// Redirect URI for an incoming request: built from the configured
    /// `[auth].public_url` when it is an absolute http(s) URL, else
    /// derived from the request's `X-Forwarded-Proto` /
    /// `X-Forwarded-Host` / `Host` headers. Without this fallback an
    /// unset `public_url` yields the relative path
    /// `/api/auth/mcp/callback`, which the AS rejects at DCR time with
    /// `invalid_client_metadata` ("should be a valid url").
    pub fn callback_url_for(&self, headers: &HeaderMap) -> Result<String, AuthError> {
        Ok(callback_url(&effective_public_url(
            &self.public_url,
            headers,
        )?))
    }
}

/// The redirect URI registered at the AS: `<public_url>/api/auth/mcp/callback`.
fn callback_url(public_url: &str) -> String {
    format!(
        "{}{}",
        public_url.trim_end_matches('/'),
        MCP_OAUTH_CALLBACK_PATH
    )
}

/// Resolve the public base URL used to build the OAuth redirect URI.
/// The configured `[auth].public_url` wins when it is an absolute
/// http(s) URL; otherwise the base is derived from the request
/// headers (dev setup on `http://localhost:8080`, or a reverse proxy
/// that sets `X-Forwarded-*`). Both `/start` and `/callback` resolve
/// it the same way, so the `redirect_uri` sent to the authorization
/// endpoint always matches the one sent in the token exchange.
fn effective_public_url(configured: &str, headers: &HeaderMap) -> Result<String, AuthError> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        if let Ok(u) = reqwest::Url::parse(trimmed) {
            if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() {
                return Ok(trimmed.trim_end_matches('/').to_string());
            }
        }
        tracing::warn!(
            configured = %trimmed,
            "[auth].public_url is not an absolute http(s) URL; deriving the MCP OAuth redirect base from request headers"
        );
    }
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|s| *s == "http" || *s == "https")
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or_else(|| {
            headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|h| !h.is_empty())
        });
    let Some(host) = host else {
        return Err(AuthError::BadRequest(
            "cannot build the MCP OAuth redirect URI: [auth].public_url is not set and the request has no Host header; \
             set `public_url` (TOML) or `NAGENT_AUTH_PUBLIC_URL` (env) to the externally reachable base URL, e.g. \"http://localhost:8080\""
                .into(),
        ));
    };
    // Header values cannot hold spaces, but they can hold `@` / `/`
    // — reject anything that could smuggle a userinfo or a path into
    // the derived URL.
    if host
        .chars()
        .any(|c| matches!(c, '@' | '/' | '\\' | '?' | '#' | '%'))
    {
        return Err(AuthError::BadRequest(format!(
            "refusing to derive the public URL from a malformed Host header `{host}`"
        )));
    }
    let base = format!("{scheme}://{host}");
    reqwest::Url::parse(&base).map_err(|e| {
        AuthError::BadRequest(format!("derived public URL `{base}` is invalid: {e}"))
    })?;
    Ok(base)
}

// ---------------------------------------------------------------------------
// Discovery (RFC 9728 / RFC 8414) — pure URL builders + HTTP fetches
// ---------------------------------------------------------------------------

/// RFC 9728 §3.1: the well-known suffix is inserted between the host
/// and the path — `https://mcp.example.com/mcp` →
/// `https://mcp.example.com/.well-known/oauth-protected-resource/mcp`,
/// plus the host-only fallback
/// `https://mcp.example.com/.well-known/oauth-protected-resource`.
fn well_known_prm_urls(resource: &reqwest::Url) -> Vec<String> {
    let origin = resource.origin().ascii_serialization();
    let path = resource.path().trim_matches('/');
    let mut urls = Vec::with_capacity(2);
    if !path.is_empty() {
        urls.push(format!(
            "{origin}/.well-known/oauth-protected-resource/{path}"
        ));
    }
    urls.push(format!("{origin}/.well-known/oauth-protected-resource"));
    urls
}

/// RFC 8414: `https://as.example.com/issuer` →
/// `https://as.example.com/.well-known/oauth-authorization-server/issuer`.
fn well_known_as_url(as_url_str: &str) -> Result<String, String> {
    let u =
        reqwest::Url::parse(as_url_str).map_err(|e| format!("invalid AS url {as_url_str}: {e}"))?;
    let origin = u.origin().ascii_serialization();
    let path = u.path().trim_matches('/');
    Ok(if path.is_empty() {
        format!("{origin}/.well-known/oauth-authorization-server")
    } else {
        format!("{origin}/.well-known/oauth-authorization-server/{path}")
    })
}

#[derive(Debug, Deserialize)]
struct PrmDoc {
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct AsDoc {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct DiscoveredAs {
    as_url: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    scopes: Option<Vec<String>>,
}

async fn get_json(
    egress: &nagent_agents::egress::EgressClient,
    url: &str,
) -> Result<serde_json::Value, String> {
    let bytes = egress
        .get(url, None)
        .await
        .map_err(|e| format!("GET {url}: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("GET {url}: parse: {e}"))
}

/// Build an egress client whose allowlist is the global
/// `[agents.mcp].allowlist` plus the given extra hosts (the MCP
/// resource's host, and each candidate AS host as vouched for by the
/// resource's PRM document).
fn egress_with_hosts(
    cfg: &McpAgentConfig,
    extra_hosts: &[String],
) -> nagent_agents::egress::EgressClient {
    let mut allowlist = cfg.allowlist.clone();
    allowlist.extend(extra_hosts.iter().cloned());
    nagent_agents::egress::EgressClient::from_shared_client(
        reqwest::Client::new(),
        nagent_agents::egress::EgressConfig {
            timeout_ms: cfg.connect_timeout_ms,
            allow_public: cfg.allow_public,
            allowlist,
            max_bytes: cfg.max_schema_bytes.max(1024),
            user_agent: "nagent-mcp-oauth".to_string(),
        },
    )
}

/// MCP-spec discovery hint: the resource server answers an
/// unauthenticated request with `401` + `WWW-Authenticate: Bearer
/// resource_metadata="<prm-url>"`. Ask the endpoint itself (a minimal
/// `initialize` POST — exactly what a client without a token sends)
/// and parse that header when present.
async fn www_authenticate_prm_hint(
    http: &reqwest::Client,
    egress: &nagent_agents::egress::EgressClient,
    resource_url: &str,
) -> Option<String> {
    egress.validate(resource_url).await.ok()?;
    let resp = http
        .post(resource_url)
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(
            serde_json::json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": {"protocolVersion": "2025-06-18",
                           "capabilities": {},
                           "clientInfo": {"name": "nagent", "version": "0.1"}},
            })
            .to_string(),
        )
        .send()
        .await
        .ok()?;
    let header = resp
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)?
        .to_str()
        .ok()?;
    // Parse `resource_metadata="…"` out of the Bearer challenge.
    let key = "resource_metadata=\"";
    let start = header.find(key)? + key.len();
    let end = header[start..].find('"')? + start;
    let url = &header[start..end];
    if url.starts_with("http://") || url.starts_with("https://") {
        Some(url.to_string())
    } else {
        None
    }
}

/// Discover the authorization server for `resource_url`: first via the
/// `WWW-Authenticate` resource_metadata hint (MCP spec), then via the
/// RFC 9728 well-known PRM URLs; then fetch the AS's RFC 8414 metadata.
/// Each candidate AS host is added to the discovery egress allowlist
/// (the resource's PRM vouches for it); the resource origin itself is
/// the final fallback (common for single-host setups).
async fn discover_as(
    cfg: &McpAgentConfig,
    resource_url: &str,
    http: &reqwest::Client,
) -> Result<DiscoveredAs, String> {
    let resource = reqwest::Url::parse(resource_url).map_err(|e| e.to_string())?;
    let resource_host = resource.host_str().unwrap_or("").to_string();
    let base_egress = egress_with_hosts(cfg, std::slice::from_ref(&resource_host));

    // Candidate PRM document URLs: the 401 hint first, then the
    // well-known guesses.
    let mut prm_urls: Vec<String> = Vec::new();
    if let Some(hint) = www_authenticate_prm_hint(http, &base_egress, resource_url).await {
        prm_urls.push(hint);
    }
    prm_urls.extend(well_known_prm_urls(&resource));

    let mut as_candidates: Vec<String> = Vec::new();
    let mut prm_scopes: Option<Vec<String>> = None;
    let mut last_err: Option<String> = None;
    for prm_url in &prm_urls {
        match get_json(&base_egress, prm_url).await {
            Ok(doc) => match serde_json::from_value::<PrmDoc>(doc) {
                Ok(prm) => {
                    if prm_scopes.is_none() {
                        prm_scopes = prm.scopes_supported;
                    }
                    as_candidates.extend(prm.authorization_servers);
                }
                Err(e) => last_err = Some(format!("PRM {prm_url}: parse: {e}")),
            },
            Err(e) => last_err = Some(e),
        }
    }
    if as_candidates.is_empty() {
        // No PRM (or unreadable): try the resource origin as the AS.
        as_candidates.push(resource.origin().ascii_serialization());
    }
    for as_url in &as_candidates {
        let as_host = reqwest::Url::parse(as_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_default();
        // The resource's PRM vouches for this AS host: allowlist it for
        // the metadata fetch (the IP blocklist still applies to
        // non-allowlisted redirects via the hardened http client).
        let egress = egress_with_hosts(cfg, &[resource_host.clone(), as_host]);
        let meta_url = well_known_as_url(as_url)?;
        let doc = match get_json(&egress, &meta_url).await {
            Ok(d) => d,
            Err(e) => {
                last_err = Some(format!("AS metadata {meta_url}: {e}"));
                continue;
            }
        };
        if let Ok(m) = serde_json::from_value::<AsDoc>(doc) {
            return Ok(DiscoveredAs {
                as_url: as_url.clone(),
                authorization_endpoint: m.authorization_endpoint,
                token_endpoint: m.token_endpoint,
                registration_endpoint: m.registration_endpoint,
                scopes: m.scopes_supported.or(prm_scopes),
            });
        }
    }
    Err(format!(
        "no oauth-authorization-server metadata found for {resource_url} (tried {} PRM URL(s){})",
        prm_urls.len(),
        last_err
            .map(|e| format!("; last error: {e}"))
            .unwrap_or_default()
    ))
}

/// RFC 7591 dynamic client registration. Returns `(client_id,
/// client_secret?)`. The `client_secret` never leaves this function's
/// POST response handling — it goes straight into the vault.
///
/// `application_type: "native"` is required by the MCP authorization
/// spec (2026-07-28): a locally-hosted web app with a localhost
/// redirect URI must register as `native`, not the OIDC-default
/// `web` — otherwise the AS rejects the registration with 400
/// `invalid_client_metadata`.
async fn dynamic_client_register(
    http: &reqwest::Client,
    egress: &nagent_agents::egress::EgressClient,
    registration_endpoint: &str,
    redirect_uri: &str,
    scope: Option<&str>,
) -> Result<(String, Option<String>), String> {
    egress
        .validate(registration_endpoint)
        .await
        .map_err(|e| format!("registration endpoint refused by egress: {e}"))?;
    let mut body = serde_json::json!({
        "client_name": "nagent",
        "application_type": "native",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(s) = scope {
        if !s.is_empty() {
            body["scope"] = serde_json::Value::String(s.to_string());
        }
    }
    let resp = http
        .post(registration_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("DCR transport: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| format!("DCR read: {e}"))?;
    if !status.is_success() {
        // The AS error body says *why* (invalid_client_metadata,
        // invalid_redirect_uri, …) — surface it truncated; it never
        // contains our secrets (we only sent public metadata).
        let mut snippet = text.chars().take(300).collect::<String>();
        if text.len() > 300 {
            snippet.push('…');
        }
        return Err(format!("DCR rejected with HTTP {status}: {snippet}"));
    }
    let doc: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("DCR parse: {e}"))?;
    let client_id = doc
        .get("client_id")
        .and_then(|v| v.as_str())
        .ok_or("DCR response missing client_id")?
        .to_string();
    let client_secret = doc
        .get("client_secret")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Ok((client_id, client_secret))
}

/// Build the authorization redirect URL (RFC 6749 + PKCE + RFC 8707
/// `resource` audience parameter).
fn build_authorize_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    resource: &str,
    scope: Option<&str>,
) -> Result<String, String> {
    let mut u = reqwest::Url::parse(authorization_endpoint).map_err(|e| e.to_string())?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("state", state);
        q.append_pair("code_challenge", code_challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("resource", resource);
        if let Some(s) = scope {
            if !s.is_empty() {
                q.append_pair("scope", s);
            }
        }
    }
    Ok(u.to_string())
}

// ---------------------------------------------------------------------------
// Vault helpers
// ---------------------------------------------------------------------------

async fn read_vault_field(
    state: &Arc<AppState>,
    user_id: uuid::Uuid,
    service: &str,
    field: &str,
) -> Option<secrecy::SecretString> {
    let auth = state.auth.as_ref()?;
    let resolver = auth.credential_resolver.as_ref()?;
    resolver
        .get_raw(user_id, service, field)
        .await
        .ok()
        .flatten()
}

async fn write_vault_fields(
    oauth: &McpOAuthState,
    user_id: uuid::Uuid,
    service: &str,
    fields: &[(&str, String)],
) -> Result<(), AuthError> {
    let mut rows = Vec::with_capacity(fields.len());
    for (k, plaintext) in fields {
        let sealed = vault_encrypt(&oauth.key, plaintext)
            .map_err(|e| AuthError::Internal(format!("mcp oauth encrypt field `{k}`: {e}")))?;
        rows.push((k.to_string(), sealed.nonce, sealed.ciphertext));
    }
    oauth
        .store
        .for_user(user_id)
        .credentials()
        .upsert(service, &rows)
        .await
        .map_err(|e| AuthError::Internal(format!("mcp oauth vault upsert: {e}")))?;
    Ok(())
}

fn audit(state: &Arc<AppState>, user_id: uuid::Uuid, name: &str, kind: &str) {
    if let Some(auth) = state.auth.as_ref() {
        auth.store.admin().events.record(NewAuthEvent {
            user_id: Some(user_id),
            kind: kind.to_string(),
            provider: "oauth_mcp".to_string(),
            ip: None,
            user_agent: None,
            target_service: Some(format!("mcp_{name}")),
        });
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn redirect_to_app(query: &str) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(axum::http::header::LOCATION, format!("/?{query}"))
        .body(axum::body::Body::empty())
        .expect("static redirect builder")
}

/// `GET /api/auth/mcp/:name/start` — discovery + DCR + 302 to the AS.
pub async fn start_handler(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let mcp = state
        .mcp
        .clone()
        .ok_or_else(|| AuthError::Internal("mcp subsystem not enabled".into()))?;
    let oauth = mcp
        .oauth
        .clone()
        .ok_or_else(|| AuthError::Internal("mcp oauth not configured (auth disabled)".into()))?;
    let service = format!("mcp_{name}");
    let row = mcp
        .oauth_store_row(&state, user.id, &name)
        .await?
        .ok_or_else(|| AuthError::BadRequest(format!("unknown MCP server `{name}`")))?;

    let resource = reqwest::Url::parse(&row.url)
        .map_err(|e| AuthError::BadRequest(format!("invalid stored url: {e}")))?;
    let resource_host = resource.host_str().unwrap_or("").to_string();
    // Hardened HTTP client for the discovery round-trips (redirect
    // hops stay on the global allowlist + the resource host).
    let discovery_http = build_http_client(
        std::time::Duration::from_millis(oauth.cfg.connect_timeout_ms),
        &{
            let mut a = oauth.cfg.allowlist.clone();
            a.push(resource_host.clone());
            a
        },
        oauth.cfg.allow_public,
        "nagent-mcp-oauth",
    );
    let discovered = discover_as(&oauth.cfg, &row.url, &discovery_http)
        .await
        .map_err(AuthError::BadRequest)?;

    // Validate the authorization + token endpoints before we ever
    // send the browser or a secret there. The AS host is allowlisted
    // too — the resource's PRM document vouched for it during
    // discovery.
    let mut as_extra = vec![resource_host.clone()];
    if let Ok(u) = reqwest::Url::parse(&discovered.as_url) {
        if let Some(h) = u.host_str() {
            as_extra.push(h.to_string());
        }
    }
    let mut as_allowlist = oauth.cfg.allowlist.clone();
    as_allowlist.extend(as_extra.iter().cloned());
    let as_egress = egress_with_hosts(&oauth.cfg, &as_extra);
    for ep in [
        &discovered.authorization_endpoint,
        &discovered.token_endpoint,
        &discovered.registration_endpoint.clone().unwrap_or_default(),
    ] {
        if ep.is_empty() {
            continue;
        }
        as_egress
            .validate(ep)
            .await
            .map_err(|e| AuthError::BadRequest(format!("AS endpoint refused by egress: {e}")))?;
    }

    let callback_url = oauth.callback_url_for(&headers)?;
    // Reuse a previously registered client when we have one.
    let (client_id, client_secret) = match read_vault_field(
        &state,
        user.id,
        &service,
        "oauth_client_id",
    )
    .await
    {
        Some(cid) if !cid.expose_secret().is_empty() => {
            let secret = read_vault_field(&state, user.id, &service, "oauth_client_secret").await;
            (cid, secret)
        }
        _ => {
            let Some(reg) = &discovered.registration_endpoint else {
                return Err(AuthError::BadRequest(
                    "this MCP server requires OAuth but offers no dynamic client registration endpoint; use a bearer token instead".into(),
                ));
            };
            let http = build_http_client(
                std::time::Duration::from_millis(oauth.cfg.connect_timeout_ms),
                &as_allowlist,
                oauth.cfg.allow_public,
                "nagent-mcp-oauth",
            );
            let scope_str = discovered.scopes.as_ref().map(|v| v.join(" "));
            let (cid, csec) = dynamic_client_register(
                &http,
                &as_egress,
                reg,
                &callback_url,
                scope_str.as_deref(),
            )
            .await
            .map_err(AuthError::BadRequest)?;
            let mut fields = vec![("oauth_client_id", cid.clone())];
            if let Some(s) = &csec {
                fields.push(("oauth_client_secret", s.clone()));
            }
            write_vault_fields(
                &oauth,
                user.id,
                &service,
                &fields
                    .iter()
                    .map(|(k, v)| (*k, v.clone()))
                    .collect::<Vec<_>>(),
            )
            .await?;
            (
                secrecy::SecretString::from(cid),
                csec.map(secrecy::SecretString::from),
            )
        }
    };

    let pkce = PkcePair::generate();
    let authorization_endpoint = discovered.authorization_endpoint.clone();
    let token_endpoint = discovered.token_endpoint.clone();
    let state_token = oauth.state.push(serde_json::json!({
        "user_id": user.id.to_string(),
        "server_name": name,
        "pkce_verifier": pkce.verifier.as_str(),
        "client_id": client_id.expose_secret(),
        "client_secret": client_secret.as_ref().map(|s| s.expose_secret().to_string()),
        "authorization_endpoint": authorization_endpoint,
        "token_endpoint": token_endpoint,
        "resource": row.url,
    }));
    let scope = discovered.scopes.as_ref().map(|v| v.join(" "));
    let authorize_url = build_authorize_url(
        &authorization_endpoint,
        client_id.expose_secret(),
        &callback_url,
        &state_token,
        &pkce.challenge,
        &row.url,
        scope.as_deref(),
    )
    .map_err(AuthError::BadRequest)?;
    audit(&state, user.id, &name, "mcp_oauth_start");
    tracing::info!(user_id = %user.id, server = %name, "mcp oauth: redirecting to authorization endpoint");
    Ok(Response::builder()
        .status(StatusCode::FOUND)
        .header(axum::http::header::LOCATION, authorize_url)
        .body(axum::body::Body::empty())
        .expect("static redirect builder"))
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// `GET /api/auth/mcp/callback?code&state` — exchange the code, store
/// the tokens in the vault, flip the row to `oauth`, re-register the
/// tools, redirect to `/?mcp_connected=<name>`.
pub async fn callback_handler(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(q): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Result<Response, AuthError> {
    let mcp = state
        .mcp
        .clone()
        .ok_or_else(|| AuthError::Internal("mcp subsystem not enabled".into()))?;
    let oauth = mcp
        .oauth
        .clone()
        .ok_or_else(|| AuthError::Internal("mcp oauth not configured".into()))?;

    let name = |reason: &'static str| redirect_to_app(&format!("mcp_error={reason}"));
    let Some(state_token) = q.state.as_deref() else {
        return Ok(name("missing_state"));
    };
    let Some(entry) = oauth.state.pop(state_token) else {
        return Ok(name("expired_state"));
    };
    let state_user_id: uuid::Uuid = entry
        .payload
        .get("user_id")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AuthError::Internal("mcp oauth state: bad user_id".into()))?;
    if state_user_id != user.id {
        return Ok(name("user_mismatch"));
    }
    let server_name = entry
        .payload
        .get("server_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(err) = q.error.as_deref() {
        tracing::warn!(user_id = %user.id, server = %server_name, error = err, "mcp oauth: AS returned an error");
        return Ok(name("oauth_error"));
    }
    let Some(code) = q.code.as_deref() else {
        return Ok(name("missing_code"));
    };
    let pkce_verifier = entry
        .payload
        .get("pkce_verifier")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let client_id = entry
        .payload
        .get("client_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let client_secret = entry
        .payload
        .get("client_secret")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let token_endpoint = entry
        .payload
        .get("token_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let auth_endpoint = entry
        .payload
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let resource = entry
        .payload
        .get("resource")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let service = format!("mcp_{server_name}");
    // Egress-validate the token endpoint once more before sending the
    // code + verifier there.
    let resource_host = reqwest::Url::parse(&resource)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default();
    // The token endpoint's own host is allowlisted as well (it was
    // vetted at /start; the AS host usually differs from the resource
    // host, e.g. mcp.shortcut.com → shortcut.com).
    let token_host = reqwest::Url::parse(&token_endpoint)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_default();
    let mut allowlist = oauth.cfg.allowlist.clone();
    allowlist.push(resource_host.clone());
    if !token_host.is_empty() {
        allowlist.push(token_host.clone());
    }
    let egress = egress_with_hosts(&oauth.cfg, &[resource_host.clone(), token_host]);
    egress
        .validate(&token_endpoint)
        .await
        .map_err(|e| AuthError::BadRequest(format!("token endpoint refused by egress: {e}")))?;
    let http = build_http_client(
        std::time::Duration::from_millis(oauth.cfg.connect_timeout_ms),
        &allowlist,
        oauth.cfg.allow_public,
        "nagent-mcp-oauth",
    );

    // Must match the redirect_uri sent in the authorize request at
    // /start — both resolve it from the same public URL rule.
    let redirect_uri = oauth.callback_url_for(&headers)?;
    let form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id.clone()),
        ("code_verifier", pkce_verifier),
    ];
    let req = http.post(&token_endpoint).form(&form);
    let req = match &client_secret {
        Some(sec) => req.basic_auth(&client_id, Some(sec)),
        None => req,
    };
    let resp = req
        .send()
        .await
        .map_err(|e| AuthError::Internal(format!("mcp oauth token exchange transport: {e}")))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| AuthError::Internal(format!("mcp oauth token read: {e}")))?;
    if !status.is_success() {
        tracing::warn!(user_id = %user.id, server = %server_name, status = %status.as_u16(), "mcp oauth: token exchange rejected");
        return Ok(name("token_exchange_failed"));
    }
    let doc: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| AuthError::Internal(format!("mcp oauth token parse: {e}")))?;
    let Some(access) = doc.get("access_token").and_then(|v| v.as_str()) else {
        return Ok(name("token_exchange_failed"));
    };
    let refresh = doc
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let scope = doc
        .get("scope")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let expires_in = doc
        .get("expires_in")
        .and_then(|v| v.as_i64())
        .unwrap_or(3600)
        .max(60);
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(expires_in);

    write_vault_fields(
        &oauth,
        user.id,
        &service,
        &[
            ("access_token", access.to_string()),
            ("refresh_token", refresh),
            (
                "token_expires_at",
                expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ),
            ("token_scope", scope),
            ("oauth_client_id", client_id),
            (
                "oauth_client_secret",
                client_secret.clone().unwrap_or_default(),
            ),
            ("oauth_token_endpoint", token_endpoint),
            ("oauth_auth_endpoint", auth_endpoint),
        ],
    )
    .await?;

    // Flip the row to oauth and re-register the tools so they are
    // callable immediately after the redirect lands.
    let scoped = oauth.store.for_user(user.id).mcp_servers();
    if let Some(row) = scoped.get(&server_name).await.map_err(AuthError::from)? {
        let _ = scoped
            .update(
                &server_name,
                nagent_db::NewMcpServer {
                    name: row.name.clone(),
                    url: row.url.clone(),
                    auth_kind: "oauth".to_string(),
                    enabled: row.enabled,
                    tool_allowlist: row.tool_allowlist.clone(),
                },
            )
            .await;
        // Tools are re-registered only when the server is enabled — a
        // disabled server stays dormant even after a successful OAuth
        // connect (the user enables it from the MCP tab).
        if row.enabled {
            let token = secrecy::SecretString::from(access.to_string());
            let mut allow = oauth.cfg.allowlist.clone();
            if !resource_host.is_empty() {
                allow.push(resource_host);
            }
            let allow_tools: Vec<String> =
                serde_json::from_str(&row.tool_allowlist).unwrap_or_default();
            let _ = register_with_endpoint(
                &mcp,
                Some(user.id),
                &server_name,
                &row.url,
                Some(token),
                &allow,
                &allow_tools,
                McpEndpoint::User {
                    server_name: server_name.clone(),
                },
                state
                    .llm
                    .as_ref()
                    .and_then(|l| l.tools_router.clone())
                    .as_ref(),
            )
            .await;
        }
    }
    audit(&state, user.id, &server_name, "mcp_oauth_connected");
    tracing::info!(user_id = %user.id, server = %server_name, "mcp oauth: connected");
    // `server_name` is a validated slug ([a-z0-9-_]) so it is safe in
    // a query string verbatim.
    Ok(redirect_to_app(&format!("mcp_connected={server_name}")))
}

// `McpState` helper used by start_handler to load the row through the
// same auth store the CRUD routes use.
impl McpState {
    async fn oauth_store_row(
        &self,
        state: &Arc<AppState>,
        user_id: uuid::Uuid,
        name: &str,
    ) -> Result<Option<nagent_db::McpServerRow>, AuthError> {
        let auth = state
            .auth
            .as_ref()
            .ok_or_else(|| AuthError::Internal("no auth backend".into()))?;
        auth.store
            .for_user(user_id)
            .mcp_servers()
            .get(name)
            .await
            .map_err(AuthError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prm_urls_insert_well_known_before_path() {
        let u = reqwest::Url::parse("https://mcp.shortcut.com/mcp").unwrap();
        let urls = well_known_prm_urls(&u);
        assert_eq!(
            urls[0],
            "https://mcp.shortcut.com/.well-known/oauth-protected-resource/mcp"
        );
        assert_eq!(
            urls[1],
            "https://mcp.shortcut.com/.well-known/oauth-protected-resource"
        );
    }

    #[test]
    fn prm_urls_root_path_omits_duplicate() {
        let u = reqwest::Url::parse("https://mcp.example.com/").unwrap();
        let urls = well_known_prm_urls(&u);
        assert_eq!(urls.len(), 1);
        assert_eq!(
            urls[0],
            "https://mcp.example.com/.well-known/oauth-protected-resource"
        );
    }

    #[test]
    fn as_metadata_url_inserts_well_known() {
        assert_eq!(
            well_known_as_url("https://as.example.com").unwrap(),
            "https://as.example.com/.well-known/oauth-authorization-server"
        );
        assert_eq!(
            well_known_as_url("https://as.example.com/issuer1").unwrap(),
            "https://as.example.com/.well-known/oauth-authorization-server/issuer1"
        );
    }

    #[test]
    fn authorize_url_carries_pkce_state_and_resource() {
        let url = build_authorize_url(
            "https://as.example.com/authorize",
            "cid-123",
            "https://nagent.example.com/api/auth/mcp/callback",
            "state-abc",
            "challenge-xyz",
            "https://mcp.shortcut.com/mcp",
            Some("read write"),
        )
        .unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "cid-123");
        assert_eq!(q["code_challenge"], "challenge-xyz");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["state"], "state-abc");
        assert_eq!(q["resource"], "https://mcp.shortcut.com/mcp");
        assert_eq!(q["scope"], "read write");
        assert_eq!(
            q["redirect_uri"],
            "https://nagent.example.com/api/auth/mcp/callback"
        );
    }

    #[test]
    fn callback_url_joins_public_url() {
        assert_eq!(
            callback_url("https://nagent.example.com/"),
            "https://nagent.example.com/api/auth/mcp/callback"
        );
        assert_eq!(
            callback_url("https://nagent.example.com"),
            "https://nagent.example.com/api/auth/mcp/callback"
        );
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap()))
            .collect()
    }

    #[test]
    fn public_url_configured_absolute_wins_over_headers() {
        let h = headers(&[("host", "localhost:8080")]);
        assert_eq!(
            effective_public_url("https://nagent.example.com/", &h).unwrap(),
            "https://nagent.example.com"
        );
        // path prefix (reverse proxy) is preserved
        assert_eq!(
            effective_public_url("https://proxy.example.com/nagent", &h).unwrap(),
            "https://proxy.example.com/nagent"
        );
    }

    #[test]
    fn public_url_empty_falls_back_to_host_header() {
        let h = headers(&[("host", "localhost:8080")]);
        assert_eq!(
            effective_public_url("", &h).unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            effective_public_url("   ", &h).unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn public_url_without_scheme_falls_back_to_headers() {
        let h = headers(&[("host", "localhost:8080")]);
        // `localhost:8080` parses as scheme `localhost` — not http(s),
        // so the request headers win.
        assert_eq!(
            effective_public_url("localhost:8080", &h).unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn forwarded_proto_and_host_are_honoured() {
        let h = headers(&[
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "nagent.example.com"),
            ("host", "internal:8080"),
        ]);
        assert_eq!(
            effective_public_url("", &h).unwrap(),
            "https://nagent.example.com"
        );
        // comma-separated proxy chains: first value wins
        let h = headers(&[
            ("x-forwarded-proto", "https, http"),
            ("x-forwarded-host", "nagent.example.com, internal"),
        ]);
        assert_eq!(
            effective_public_url("", &h).unwrap(),
            "https://nagent.example.com"
        );
    }

    #[test]
    fn public_url_missing_and_no_host_is_a_clear_error() {
        let h = HeaderMap::new();
        let err = effective_public_url("", &h).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("NAGENT_AUTH_PUBLIC_URL"), "got: {msg}");
    }

    #[test]
    fn host_header_with_url_tricks_is_rejected() {
        let h = headers(&[("host", "evil.com@localhost:8080")]);
        assert!(effective_public_url("", &h).is_err());
        let h = headers(&[("host", "localhost:8080/x")]);
        assert!(effective_public_url("", &h).is_err());
    }

    /// Minimal mock authorization server: serves the RFC 9728 PRM, the
    /// RFC 8414 AS metadata, and the RFC 7591 registration endpoint.
    /// Returns the address plus a log of the registration request bodies.
    async fn spawn_mock_as() -> (std::net::SocketAddr, Arc<tokio::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let reg_bodies = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let reg_bodies2 = Arc::clone(&reg_bodies);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let reg_bodies = Arc::clone(&reg_bodies2);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                            }
                        }
                        if let Some(h) = header_end {
                            let headers = String::from_utf8_lossy(&buf[..h]).to_string();
                            let len: usize = headers
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= h + len {
                                break;
                            }
                        }
                    }
                    let line_end = buf
                        .windows(2)
                        .position(|w| w == b"\r\n")
                        .unwrap_or(buf.len());
                    let request_line = String::from_utf8_lossy(&buf[..line_end]).to_string();
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let base = format!("http://{addr}");
                    let (status, extra_headers, body) = match path.as_str() {
                        "/mcp" => (
                            "401 Unauthorized",
                            format!(
                                "www-authenticate: Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"\r\n"
                            ),
                            "{}".to_string(),
                        ),
                        p if p.ends_with("/.well-known/oauth-protected-resource/mcp")
                            || p.ends_with("/.well-known/oauth-protected-resource") =>
                        {
                            (
                                "200 OK",
                                String::new(),
                                serde_json::json!({
                                    "resource": format!("{base}/mcp"),
                                    "authorization_servers": [base],
                                    "scopes_supported": ["mcp:read", "mcp:write"],
                                })
                                .to_string(),
                            )
                        }
                        p if p.ends_with("/.well-known/oauth-authorization-server") => (
                            "200 OK",
                            String::new(),
                            serde_json::json!({
                                "issuer": base,
                                "authorization_endpoint": format!("{base}/authorize"),
                                "token_endpoint": format!("{base}/token"),
                                "registration_endpoint": format!("{base}/register"),
                            })
                            .to_string(),
                        ),
                        "/register" => {
                            // Record the registration body so the test
                            // can assert the MCP-mandated
                            // `application_type: "native"` is sent.
                            let h = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0) + 4;
                            reg_bodies
                                .lock()
                                .await
                                .push(String::from_utf8_lossy(&buf[h..]).to_string());
                            (
                                "201 Created",
                                String::new(),
                                serde_json::json!({"client_id": "cid-mock-1"}).to_string(),
                            )
                        }
                        _ => ("404 Not Found", String::new(), "{}".to_string()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (addr, reg_bodies)
    }

    #[tokio::test]
    async fn discover_as_and_dcr_against_mock_as() {
        let (addr, reg_bodies) = spawn_mock_as().await;
        let resource = format!("http://{addr}/mcp");
        let cfg = McpAgentConfig {
            allow_public: true, // test: loopback mock
            allowlist: vec!["*".to_string()],
            connect_timeout_ms: 2000,
            ..Default::default()
        };
        let http = build_http_client(
            std::time::Duration::from_millis(2000),
            &["*".to_string()],
            true,
            "nagent-mcp-oauth-test",
        );
        // The mock answers POST /mcp with 401 + WWW-Authenticate
        // resource_metadata — discovery must follow that hint first.
        let discovered = discover_as(&cfg, &resource, &http)
            .await
            .expect("discovery");
        assert_eq!(
            discovered.authorization_endpoint,
            format!("http://{addr}/authorize")
        );
        assert_eq!(discovered.token_endpoint, format!("http://{addr}/token"));
        assert_eq!(
            discovered.registration_endpoint.as_deref(),
            Some(format!("http://{addr}/register").as_str())
        );
        assert_eq!(
            discovered.scopes.as_deref(),
            Some(vec!["mcp:read".to_string(), "mcp:write".to_string()].as_slice())
        );

        let egress = egress_with_hosts(&cfg, &["*".to_string()]);
        let reg = discovered.registration_endpoint.clone().unwrap();
        let (cid, csec) = dynamic_client_register(
            &http,
            &egress,
            &reg,
            "https://nagent.example.com/api/auth/mcp/callback",
            Some("mcp:read mcp:write"),
        )
        .await
        .expect("DCR");
        assert_eq!(cid, "cid-mock-1");
        assert!(csec.is_none());
        // MCP spec (2026-07-28): localhost clients MUST register with
        // application_type "native" — assert the body carries it.
        let bodies = reg_bodies.lock().await;
        assert_eq!(bodies.len(), 1);
        let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        assert_eq!(sent["application_type"], "native");
        assert_eq!(sent["scope"], "mcp:read mcp:write");
        assert_eq!(sent["token_endpoint_auth_method"], "none");
        drop(bodies);

        let pkce = PkcePair::generate();
        let url = build_authorize_url(
            &discovered.authorization_endpoint,
            &cid,
            "https://nagent.example.com/api/auth/mcp/callback",
            "state-1",
            &pkce.challenge,
            &resource,
            discovered.scopes.as_ref().map(|v| v.join(" ")).as_deref(),
        )
        .unwrap();
        let parsed = reqwest::Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().collect();
        assert_eq!(q["resource"], resource.as_str());
        assert_eq!(q["code_challenge"], pkce.challenge.as_str());
        assert_eq!(q["scope"], "mcp:read mcp:write");
    }
}
