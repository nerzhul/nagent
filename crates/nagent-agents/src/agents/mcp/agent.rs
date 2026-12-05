//! `McpToolAgent` — one remote MCP tool exposed as an
//! [`Agent`](crate::agents::Agent) named `mcp_<server>_<tool>`.
//!
//! The name prefix is the collision guard: a remote tool named
//! `web_fetch` registers as `mcp_sandbox_web_fetch`, never as
//! `web_fetch`, so it cannot shadow a built-in agent.

use std::sync::Arc;

use secrecy::ExposeSecret;
use serde_json::Value;

use crate::agents::mcp::client::{McpClient, McpClientCache, McpConnectParams, McpToolSpec};
use crate::agents::mcp::mcp_server_source;
use crate::agents::{Agent, AgentError, ConfirmationDecision, UserContext};
use crate::config::{McpAgentConfig, McpAuthKind, McpServerConfig};

/// Max length of each slug component in the agent name.
const MAX_SLUG_PART: usize = 32;
/// Max total length of the `mcp_<server>_<tool>` agent name.
const MAX_AGENT_NAME: usize = 96;
/// Cap on the description surfaced to the LLM (remote descriptions
/// are untrusted input).
const MAX_DESCRIPTION: usize = 2048;

/// Sanitise a remote name component to `[a-z0-9_]` so it is safe to
/// embed in the agent name (the LLM tool-call parser and the
/// `/v1/agents/:name/invoke` URL both expect that charset).
pub fn sanitize_slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_SLUG_PART));
    for c in s.chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else if c.is_ascii_uppercase() {
            c.to_ascii_lowercase()
        } else {
            '_'
        };
        if out.len() >= MAX_SLUG_PART {
            break;
        }
        out.push(c);
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        out.push('x');
    }
    out
}

/// Max recursion depth for [`sanitize_args`] — remote schemas are
/// untrusted input, so the walk must be bounded.
const MAX_SCHEMA_DEPTH: usize = 8;

/// Filter LLM-supplied `args` against the remote `inputSchema` before
/// forwarding them to `tools/call`. Strict MCP servers (pydantic
/// `extra="forbid"`, i.e. `additionalProperties: false` in the
/// emitted schema — Shortcut's `list_stories` is one) reject the
/// **whole call** when the model hallucinates an extra property
/// (`query`), so the proxy drops undeclared keys first. Keys are
/// kept when the schema explicitly allows extras
/// (`additionalProperties: true` or a subschema) or declares no
/// `properties` at all (free-form object). Nested objects and arrays
/// are sanitized recursively against their subschemas, depth-capped.
fn sanitize_args(schema: &Value, args: &Value) -> Value {
    sanitize_value(schema, args, 0)
}

/// Top-level `args` keys that [`sanitize_args`] is about to drop,
/// matching its strictness rule (`properties` declared and
/// `additionalProperties` neither `true` nor a subschema).
///
/// Diagnostics only: a misnamed argument (the model sending `team`
/// where the remote schema says `group_id`) would otherwise vanish
/// without a trace. Nested drops are not reported; only key names are
/// returned, never values (AGENTS.md §6).
fn undeclared_keys(schema: &Value, args: &Value) -> Vec<String> {
    let (Some(args), Some(props)) = (
        args.as_object(),
        schema.get("properties").and_then(|p| p.as_object()),
    ) else {
        return Vec::new();
    };
    let keeps_unknown = match schema.get("additionalProperties") {
        Some(Value::Bool(true)) => true,
        Some(extra) => extra.is_object(),
        None => false,
    };
    if keeps_unknown {
        return Vec::new();
    }
    args.keys()
        .filter(|k| !props.contains_key(*k))
        .cloned()
        .collect()
}

fn sanitize_value(schema: &Value, value: &Value, depth: usize) -> Value {
    if depth > MAX_SCHEMA_DEPTH || !schema.is_object() {
        return value.clone();
    }
    match value {
        Value::Object(map) => {
            let props = schema.get("properties").and_then(|p| p.as_object());
            let Some(props) = props else {
                // Free-form object schema: nothing declared, keep as-is.
                return value.clone();
            };
            let additional = schema.get("additionalProperties");
            // Strict-by-default when `properties` is declared: unknown
            // keys are dropped unless the schema explicitly allows
            // them (`true` or a subschema). A spec-compliant server
            // that silently accepts extras ignores them anyway, so
            // dropping is harmless there and saves the call on strict
            // servers.
            let keep_unknown_verbatim = matches!(additional, Some(Value::Bool(true)));
            let unknown_subschema = additional.and_then(|a| a.as_object());
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                match props.get(k) {
                    Some(sub) if sub.is_object() => {
                        out.insert(k.clone(), sanitize_value(sub, v, depth + 1));
                    }
                    Some(_) => {
                        out.insert(k.clone(), v.clone());
                    }
                    None => {
                        if keep_unknown_verbatim {
                            out.insert(k.clone(), v.clone());
                        } else if let Some(extra) = unknown_subschema {
                            out.insert(
                                k.clone(),
                                sanitize_value(&Value::Object(extra.clone()), v, depth + 1),
                            );
                        }
                        // else: additionalProperties false/absent → drop.
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => match schema.get("items") {
            Some(item_schema) if item_schema.is_object() => Value::Array(
                items
                    .iter()
                    .map(|v| sanitize_value(item_schema, v, depth + 1))
                    .collect(),
            ),
            _ => value.clone(),
        },
        _ => {
            // Schema wants an object but the LLM sent a scalar/array:
            // coerce to `{}` so a strict server does not reject on the
            // top-level type.
            if schema.get("type").and_then(|t| t.as_str()) == Some("object") {
                Value::Object(Default::default())
            } else {
                value.clone()
            }
        }
    }
}

/// Where the connection parameters for this agent's server come from.
#[derive(Debug, Clone)]
pub enum McpEndpoint {
    /// Operator-configured server (`[agents.mcp].servers[]`).
    Static(McpServerConfig),
    /// Per-user server: the row is resolved through the process-wide
    /// [`McpServerSource`](crate::agents::mcp::McpServerSource) and the bearer token through the vault
    /// (`UserContext::secret("mcp_<name>", "access_token")`).
    User { server_name: String },
}

/// One remote MCP tool as a chat agent.
pub struct McpToolAgent {
    agent_name: String,
    description: String,
    server_name: String,
    tool: McpToolSpec,
    endpoint: McpEndpoint,
    clients: Arc<McpClientCache>,
    cfg: Arc<McpAgentConfig>,
}

impl std::fmt::Debug for McpToolAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpToolAgent")
            .field("agent_name", &self.agent_name)
            .field("server_name", &self.server_name)
            .field("tool", &self.tool.name)
            .finish()
    }
}

impl McpToolAgent {
    /// Build one agent for `tool` on the server described by
    /// `endpoint`.
    pub fn new(
        server_name: &str,
        tool: McpToolSpec,
        endpoint: McpEndpoint,
        clients: Arc<McpClientCache>,
        cfg: Arc<McpAgentConfig>,
    ) -> Self {
        let server_slug = sanitize_slug(server_name);
        let tool_slug = sanitize_slug(&tool.name);
        let mut agent_name = format!("mcp_{server_slug}_{tool_slug}");
        agent_name.truncate(MAX_AGENT_NAME);
        let mut description = format!(
            "[MCP server `{server_name}`] {}",
            if tool.description.is_empty() {
                tool.name.as_str()
            } else {
                tool.description.as_str()
            }
        );
        if description.len() > MAX_DESCRIPTION {
            description.truncate(MAX_DESCRIPTION);
            description.push('…');
        }
        Self {
            agent_name,
            description,
            server_name: server_name.to_string(),
            tool,
            endpoint,
            clients,
            cfg,
        }
    }

    /// Resolve the connection parameters for the calling user.
    /// Returns `(cache_key, url, token, allowlist)`.
    async fn resolve_endpoint(
        &self,
        ctx: &UserContext,
    ) -> Result<(String, String, Option<secrecy::SecretString>, Vec<String>), AgentError> {
        match &self.endpoint {
            McpEndpoint::Static(server) => {
                if !server.enabled {
                    return Err(AgentError::AgentFailed(format!(
                        "mcp server '{}' is disabled by the operator",
                        self.server_name
                    )));
                }
                let mut allowlist = self.cfg.allowlist.clone();
                allowlist.extend(server.host_allowlist.iter().cloned());
                Ok((
                    format!("op:{}", self.server_name),
                    server.url.clone(),
                    server.token.clone(),
                    allowlist,
                ))
            }
            McpEndpoint::User { server_name } => {
                let Some(source) = mcp_server_source() else {
                    return Err(AgentError::AgentFailed(
                        "mcp: per-user server source not wired in this build".into(),
                    ));
                };
                let row = source
                    .server(ctx.user_id(), server_name)
                    .await?
                    .ok_or_else(|| {
                        AgentError::AgentFailed(format!(
                            "mcp server '{server_name}' is not registered for this user"
                        ))
                    })?;
                if !row.enabled {
                    return Err(AgentError::AgentFailed(format!(
                        "mcp server '{server_name}' is disabled"
                    )));
                }
                // Per-user servers are guarded by the global
                // operator allowlist only — fail-closed when empty.
                if self.cfg.allowlist.is_empty() && !self.cfg.allow_public {
                    return Err(AgentError::SandboxDenied(
                        "mcp: no [agents.mcp].allowlist configured, per-user MCP servers are refused"
                            .into(),
                    ));
                }
                let token = match row.auth {
                    McpAuthKind::None => None,
                    McpAuthKind::Bearer | McpAuthKind::Oauth => {
                        let service = format!("mcp_{server_name}");
                        let stored = match ctx.secret(&service, "access_token").await {
                            Ok(Some(t)) => Some(t),
                            Ok(None) => None,
                            Err(e) => return Err(e),
                        };
                        // OAuth: proactively refresh when the stored
                        // access token is expired (or within 60 s of
                        // expiry) so the MCP call does not 401 first.
                        let token = if row.auth == McpAuthKind::Oauth {
                            match maybe_refresh_oauth(ctx, &service, &row.url, &self.cfg).await? {
                                Some(fresh) => Some(fresh),
                                None => stored,
                            }
                        } else {
                            stored
                        };
                        match token {
                            Some(t) => Some(t),
                            None => {
                                return Err(AgentError::CredentialsMissing {
                                    service,
                                    field: "access_token".into(),
                                });
                            }
                        }
                    }
                };
                Ok((
                    format!("user:{}:{server_name}", ctx.user_id()),
                    row.url,
                    token,
                    self.cfg.allowlist.clone(),
                ))
            }
        }
    }

    /// Whether this server's `tool_allowlist` (if any) admits the
    /// tool. Checked on every invoke because per-user rows can
    /// change between registration and call.
    fn tool_allowed(&self) -> Result<(), AgentError> {
        let allow = match &self.endpoint {
            McpEndpoint::Static(s) => &s.tool_allowlist,
            McpEndpoint::User { .. } => {
                // Resolved per call in `invoke` (the row is
                // user-scoped); the static spec here is the
                // registration-time snapshot, checked again below.
                return Ok(());
            }
        };
        if !allow.is_empty() && !allow.iter().any(|t| t == &self.tool.name) {
            return Err(AgentError::InvalidArguments(format!(
                "tool '{}' is not in the allowlist of mcp server '{}'",
                self.tool.name, self.server_name
            )));
        }
        Ok(())
    }

    async fn client_for(&self, ctx: &UserContext) -> Result<Arc<McpClient>, AgentError> {
        let (key, url, token, allowlist) = self.resolve_endpoint(ctx).await?;
        let cfg = Arc::clone(&self.cfg);
        self.clients
            .get_or_build(&key, move || {
                let url = url.clone();
                let token = token.clone();
                let allowlist = allowlist.clone();
                Box::pin(async move {
                    McpClient::connect(McpConnectParams::from_config(
                        &cfg,
                        &url,
                        token,
                        allowlist,
                        "nagent-mcp",
                    ))
                    .await
                })
            })
            .await
    }
}

/// True when an `AgentError` from a remote call looks like an
/// authentication failure ("401", "auth required", "unauthorized").
/// rmcp surfaces HTTP 401s inside the transport error string, so a
/// substring match on the lowercased message is the practical signal.
fn looks_like_auth_error(e: &AgentError) -> bool {
    let s = e.to_string().to_lowercase();
    s.contains("401") || s.contains("auth required") || s.contains("unauthorized")
}

/// Refresh the OAuth access token for `service` (`mcp_<name>`) when
/// the stored `token_expires_at` is missing, unparseable, or within
/// 60 s of expiry. Returns the fresh access token, or `None` when no
/// refresh was needed / possible (the caller then falls back to the
/// stored token and lets a 401 trigger the reactive path).
async fn maybe_refresh_oauth(
    ctx: &UserContext,
    service: &str,
    server_url: &str,
    cfg: &McpAgentConfig,
) -> Result<Option<secrecy::SecretString>, AgentError> {
    let expires_raw = match ctx.secret(service, "token_expires_at").await {
        Ok(Some(v)) => v,
        _ => return Ok(None),
    };
    if !super::oauth::token_expires_within(expires_raw.expose_secret(), 60) {
        return Ok(None); // still valid
    }
    force_refresh_oauth(ctx, service, server_url, cfg).await
}

/// Force a `grant_type=refresh_token` round-trip against the stored
/// `oauth_token_endpoint`, persist the rotated tokens through
/// `UserContext::update_secret`, and return the new access token.
/// `Ok(None)` when no refresh token is stored (bearer servers, or an
/// OAuth server that never issued one).
async fn force_refresh_oauth(
    ctx: &UserContext,
    service: &str,
    server_url: &str,
    cfg: &McpAgentConfig,
) -> Result<Option<secrecy::SecretString>, AgentError> {
    let refresh_token = match ctx.secret(service, "refresh_token").await {
        Ok(Some(t)) if !t.expose_secret().is_empty() => t,
        _ => return Ok(None),
    };
    let token_endpoint = match ctx.secret(service, "oauth_token_endpoint").await {
        Ok(Some(t)) if !t.expose_secret().is_empty() => t,
        _ => return Ok(None),
    };
    let client_id = ctx.secret(service, "oauth_client_id").await.ok().flatten();
    let client_secret = ctx
        .secret(service, "oauth_client_secret")
        .await
        .ok()
        .flatten();

    // The transport itself (egress validation of the token endpoint,
    // form POST, Basic auth for confidential clients, response parsing,
    // expiry computation) is shared with the server-side
    // registration-time refresh — see `super::oauth`. Only the
    // persistence differs: here it goes through
    // `UserContext::update_secret` so the agents crate never touches
    // the vault directly.
    let rotated = super::oauth::refresh_oauth_tokens(
        &refresh_token,
        token_endpoint.expose_secret(),
        client_id.as_ref(),
        client_secret.as_ref(),
        server_url,
        cfg,
    )
    .await?;

    let mut fields: Vec<(&str, secrecy::SecretString)> =
        vec![("access_token", rotated.access_token.clone())];
    if let Some(rt) = &rotated.refresh_token {
        fields.push(("refresh_token", rt.clone()));
    }
    fields.push((
        "token_expires_at",
        secrecy::SecretString::from(
            rotated
                .expires_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ),
    ));
    ctx.update_secret(service, &fields).await?;
    Ok(Some(rotated.access_token))
}

#[async_trait::async_trait]
impl Agent for McpToolAgent {
    fn name(&self) -> &str {
        &self.agent_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> Value {
        // Pass the remote inputSchema through verbatim — it is
        // already the `{type: object, …}` shape the tool loop
        // expects. A non-object schema (hostile server) is replaced
        // by an empty object schema so the LLM layer never sees a
        // malformed `parameters`.
        if self.tool.schema.is_object() {
            self.tool.schema.clone()
        } else {
            serde_json::json!({"type": "object", "properties": {}})
        }
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        self.tool_allowed()?;
        // Per-user rows carry their own allowlist — re-check it here.
        if let McpEndpoint::User { server_name } = &self.endpoint
            && let Some(source) = mcp_server_source()
            && let Some(row) = source.server(ctx.user_id(), server_name).await?
            && !row.tool_allowlist.is_empty()
            && !row.tool_allowlist.iter().any(|t| t == &self.tool.name)
        {
            return Err(AgentError::InvalidArguments(format!(
                "tool '{}' is not in the allowlist of mcp server '{server_name}'",
                self.tool.name
            )));
        }
        let client = self.client_for(ctx).await?;
        // Drop LLM-hallucinated arguments the remote inputSchema does
        // not declare — strict servers reject the whole call otherwise.
        let dropped = undeclared_keys(&self.tool.schema, &args);
        if !dropped.is_empty() {
            // Key names only — argument values never reach the log
            // (AGENTS.md §6).
            tracing::debug!(
                tool = %self.tool.name,
                server = %self.server_name,
                dropped = ?dropped,
                "mcp: dropped arguments the remote schema does not declare"
            );
        }
        let args = sanitize_args(&self.tool.schema, &args);
        let result = client.call_tool(&self.tool.name, args.clone()).await;
        // Reactive OAuth refresh: on an auth-looking failure from a
        // per-user server, rotate the token once, drop the cached
        // client, and retry the call a single time.
        match result {
            Err(e) => {
                if looks_like_auth_error(&e)
                    && let McpEndpoint::User { server_name } = &self.endpoint
                {
                    let service = format!("mcp_{server_name}");
                    if let Ok((key, url, _token, _allow)) = self.resolve_endpoint(ctx).await
                        && let Ok(Some(_fresh)) =
                            force_refresh_oauth(ctx, &service, &url, &self.cfg).await
                    {
                        self.clients.remove(&key);
                        if let Ok(client) = self.client_for(ctx).await {
                            return client.call_tool(&self.tool.name, args).await;
                        }
                    }
                }
                Err(e)
            }
            ok => ok,
        }
    }

    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // MCP annotation hints → confirmation posture. Defaults are
        // the safe ones (unannotated remote tool = gated):
        // destructive or open-world → always ask; read-only → allow.
        if self.tool.destructive || self.tool.open_world {
            ConfirmationDecision::NeedsConfirmation {
                reason: format!(
                    "MCP tool `{}` on server `{}` may modify external state (destructive/open-world); confirm before running",
                    self.tool.name, self.server_name
                ),
            }
        } else if self.tool.read_only {
            ConfirmationDecision::Allow
        } else {
            ConfirmationDecision::NeedsConfirmation {
                reason: format!(
                    "MCP tool `{}` on remote server `{}` is not marked read-only; confirm before running",
                    self.tool.name, self.server_name
                ),
            }
        }
    }

    fn untrusted_output(&self) -> bool {
        // Remote content is untrusted by definition — the tool loop
        // wraps the result in the untrusted-input fence.
        true
    }

    fn allow_session_override(&self) -> bool {
        // Destructive remote tools never get the session-wide
        // "always allow" bypass — every call asks.
        !self.tool.destructive
    }

    fn allow_permanent_override(&self) -> bool {
        // Same posture for the persisted "Toujours autoriser"
        // grant (plan 1796470390095): destructive remote tools
        // stay pinned to always-ask across sessions.
        !self.tool.destructive
    }

    fn keywords(&self) -> &'static [&'static str] {
        &["mcp", "remote", "server"]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::mcp::client::McpToolSpec;
    use crate::config::McpAgentConfig;
    use crate::services::ServiceRegistry;

    fn spec(name: &str, read_only: bool, destructive: bool, open_world: bool) -> McpToolSpec {
        McpToolSpec {
            name: name.to_string(),
            description: format!("desc of {name}"),
            schema: serde_json::json!({"type": "object", "properties": {}}),
            read_only,
            destructive,
            open_world,
        }
    }

    fn agent(server: &str, tool: McpToolSpec) -> McpToolAgent {
        McpToolAgent::new(
            server,
            tool,
            McpEndpoint::Static(crate::config::McpServerConfig {
                name: server.to_string(),
                url: "https://mcp.example.internal/".into(),
                token: None,
                tool_allowlist: Vec::new(),
                host_allowlist: vec!["mcp.example.internal".into()],
                enabled: true,
            }),
            Arc::new(crate::agents::mcp::client::McpClientCache::new()),
            Arc::new(McpAgentConfig::default()),
        )
    }

    fn ctx() -> UserContext {
        UserContext::for_tests(uuid::Uuid::nil(), ServiceRegistry::empty().into_arc())
    }

    #[test]
    fn sanitize_args_drops_undeclared_properties_on_strict_schema() {
        // Shortcut's `list_stories` case: `additionalProperties:
        // false`, the LLM added a `query` field, the server rejected
        // the whole call. The proxy must drop it before forwarding.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "team_id": {"type": "string"},
                "limit": {"type": "integer"},
            },
            "additionalProperties": false,
        });
        let args = serde_json::json!({"team_id": "eng", "query": "bug", "limit": 10});
        assert_eq!(
            sanitize_args(&schema, &args),
            serde_json::json!({"team_id": "eng", "limit": 10})
        );
    }

    #[test]
    fn sanitize_args_drops_unknown_keys_when_properties_declared_without_additional() {
        // `properties` present + `additionalProperties` absent:
        // strict-by-default, unknown keys are dropped (a compliant
        // server that ignores extras loses nothing).
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
        });
        let args = serde_json::json!({"id": "42", "extra": true});
        assert_eq!(
            sanitize_args(&schema, &args),
            serde_json::json!({"id": "42"})
        );
    }

    #[test]
    fn sanitize_args_keeps_unknown_keys_when_additional_properties_true() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "additionalProperties": true,
        });
        let args = serde_json::json!({"id": "42", "anything": [1, 2]});
        assert_eq!(sanitize_args(&schema, &args), args);
    }

    #[test]
    fn undeclared_keys_matches_what_sanitize_args_drops() {
        // Shortcut's `create_story` case: the model names the group
        // `team` while the remote schema declares `group_id`, so the
        // setting is lost. The diagnostic must report exactly the keys
        // the sanitizer drops, and never claim a key is dropped when
        // the schema accepts extras.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "group_id": {"type": "string"},
                "workflow_state_id": {"type": "integer"},
            },
            "additionalProperties": false,
        });
        let args = serde_json::json!({
            "group_id": "abc",
            "workflow_state_id": 500000002,
            "team": "Vultures",
            "preview": true,
        });
        let mut dropped = undeclared_keys(&schema, &args);
        dropped.sort();
        assert_eq!(dropped, vec!["preview".to_string(), "team".to_string()]);

        let loose = serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "additionalProperties": true,
        });
        assert!(undeclared_keys(&loose, &args).is_empty());
        assert!(undeclared_keys(&serde_json::json!({"type": "object"}), &args).is_empty());
    }

    #[test]
    fn sanitize_args_recurses_into_nested_objects_and_arrays() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "filter": {
                    "type": "object",
                    "properties": {"status": {"type": "string"}},
                    "additionalProperties": false,
                },
                "ids": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {"id": {"type": "string"}},
                        "additionalProperties": false,
                    },
                },
            },
            "additionalProperties": false,
        });
        let args = serde_json::json!({
            "filter": {"status": "open", "query": "drop me"},
            "ids": [{"id": "1", "junk": 0}, {"id": "2"}],
            "top_level_junk": 1,
        });
        assert_eq!(
            sanitize_args(&schema, &args),
            serde_json::json!({
                "filter": {"status": "open"},
                "ids": [{"id": "1"}, {"id": "2"}],
            })
        );
    }

    #[test]
    fn sanitize_args_passthrough_when_no_properties_and_coerces_non_object() {
        // Free-form schema (no `properties`): untouched.
        let schema = serde_json::json!({"type": "object"});
        let args = serde_json::json!({"anything": {"goes": [1]}});
        assert_eq!(sanitize_args(&schema, &args), args);
        // Object-typed schema but the LLM sent a scalar → `{}`.
        let strict = serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "additionalProperties": false,
        });
        assert_eq!(
            sanitize_args(&strict, &serde_json::json!("nope")),
            serde_json::json!({})
        );
        // Non-object schema, non-object value → untouched.
        let arr_schema = serde_json::json!({"type": "array"});
        assert_eq!(
            sanitize_args(&arr_schema, &serde_json::json!([1, 2])),
            serde_json::json!([1, 2])
        );
    }

    #[test]
    fn sanitize_slug_normalises_hostile_names() {
        assert_eq!(sanitize_slug("My Tool!"), "my_tool");
        assert_eq!(sanitize_slug("../../etc"), "______etc");
        assert_eq!(sanitize_slug(""), "x");
        assert!(sanitize_slug("averylongnamecomponentslugvalue").len() <= MAX_SLUG_PART);
    }

    #[test]
    fn remote_tool_named_web_fetch_cannot_shadow_builtin() {
        let a = agent("sandbox", spec("web_fetch", false, true, true));
        assert_eq!(a.name(), "mcp_sandbox_web_fetch");
        assert_ne!(a.name(), "web_fetch");
    }

    #[test]
    fn confirmation_mapping_follows_annotations() {
        // destructive → always confirm, no session override
        let a = agent("sandbox", spec("run", false, true, true));
        match a.requires_confirmation(&ctx(), &Value::Null) {
            ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("run"));
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
        assert!(!a.allow_session_override());
        assert!(!a.allow_permanent_override());
        assert!(a.untrusted_output());

        // read-only → allow, session override ok
        let ro = agent("sandbox", spec("list", true, false, false));
        assert!(ro.requires_confirmation(&ctx(), &Value::Null).is_allowed());
        assert!(ro.allow_session_override());
        assert!(ro.allow_permanent_override());

        // unannotated (defaults: not read-only) → confirm
        let un = agent("sandbox", spec("mystery", false, false, false));
        assert!(!un.requires_confirmation(&ctx(), &Value::Null).is_allowed());
    }

    #[test]
    fn schema_passthrough_and_non_object_fallback() {
        let a = agent("sandbox", spec("run", false, true, true));
        assert_eq!(
            a.parameters_schema().get("type").and_then(|t| t.as_str()),
            Some("object")
        );
        let mut bad = spec("bad", true, false, false);
        bad.schema = Value::String("not a schema".into());
        let b = agent("sandbox", bad);
        assert_eq!(
            b.parameters_schema().get("type").and_then(|t| t.as_str()),
            Some("object")
        );
    }

    #[test]
    fn static_tool_allowlist_gates_invoke() {
        let mut server = crate::config::McpServerConfig {
            name: "sandbox".into(),
            url: "https://mcp.example.internal/".into(),
            token: None,
            tool_allowlist: vec!["run".into()],
            host_allowlist: vec!["mcp.example.internal".into()],
            enabled: true,
        };
        let a = McpToolAgent::new(
            "sandbox",
            spec("delete_everything", false, true, true),
            McpEndpoint::Static(server.clone()),
            Arc::new(crate::agents::mcp::client::McpClientCache::new()),
            Arc::new(McpAgentConfig::default()),
        );
        server.tool_allowlist = vec!["run".into()];
        let b = McpToolAgent::new(
            "sandbox",
            spec("run", false, true, true),
            McpEndpoint::Static(server),
            Arc::new(crate::agents::mcp::client::McpClientCache::new()),
            Arc::new(McpAgentConfig::default()),
        );
        // `a`'s tool is not in the allowlist → tool_allowed refuses
        // before any network call.
        let err = a.tool_allowed();
        assert!(matches!(err, Err(AgentError::InvalidArguments(_))));
        assert!(b.tool_allowed().is_ok());
    }
}
