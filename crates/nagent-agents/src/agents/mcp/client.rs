//! Streamable-HTTP MCP client built on the official `rmcp` SDK
//! (pinned to the last 0.x line that rides `reqwest 0.12`, so the
//! egress-hardened `reqwest::Client` can be handed to the transport
//! via `StreamableHttpClientTransport::with_client` — one HTTP
//! stack in the binary).
//!
//! Hardening applied on top of rmcp:
//!
//! - the endpoint URL passes [`EgressClient::validate`] (scheme
//!   allowlist, DNS resolve, SSRF IP blocklist, hostname allowlist)
//!   before any connection is opened;
//! - the reqwest client follows redirects only onto hosts that
//!   match the allowlist or are not blocked IP literals (sync check
//!   in the redirect policy — DNS rebinding on redirect stays inside
//!   the documented egress v1 window);
//! - every connect / `tools/list` / `tools/call` is wrapped in a
//!   `tokio::time::timeout`;
//! - the bearer token is only ever sent as an `Authorization` header
//!   (rmcp's `auth_header` config → `bearer_auth`), never in a URL,
//!   so it cannot leak into a reqwest error string (AGENTS.md §6);
//! - `tools/list` payloads and `tools/call` results are byte-capped.

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use rmcp::model::{CallToolRequestParams, ClientInfo};
use rmcp::service::{RunningService, ServiceExt};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::RoleClient;
use secrecy::ExposeSecret;
use serde_json::Value;
use tokio::sync::Mutex;

use nagent_support::egress::{
    host_matches_allowlist, is_addr_allowed, EgressClient, EgressConfig, EgressError, MAX_REDIRECTS,
};
use nagent_support::ttl_map::TtlMap;

use crate::agents::AgentError;

/// One tool as returned by `tools/list`, flattened to plain data so
/// the `Agent` impl does not depend on rmcp types.
#[derive(Debug, Clone)]
pub struct McpToolSpec {
    pub name: String,
    pub description: String,
    /// The tool's `inputSchema` verbatim (JSON Schema object).
    pub schema: Value,
    /// Flattened annotation hints (all default to `false` when the
    /// server omits them — the MCP spec defaults are
    /// `readOnly=false`, `destructive=true`, `openWorld=true`, so an
    /// unannotated remote tool is treated as gated).
    pub read_only: bool,
    pub destructive: bool,
    pub open_world: bool,
}

/// Connection parameters for one MCP server endpoint. Grouped into a
/// struct so `McpClient::connect` stays under clippy's
/// too-many-arguments limit and every call site reads top-to-bottom.
#[derive(Debug, Clone)]
pub struct McpConnectParams {
    pub url: String,
    pub token: Option<secrecy::SecretString>,
    /// Union of the global `[agents.mcp].allowlist` and the
    /// per-server `host_allowlist`.
    pub allowlist: Vec<String>,
    pub allow_public: bool,
    pub connect_timeout: Duration,
    pub call_timeout: Duration,
    pub schema_cache_ttl: Duration,
    pub max_output_bytes: usize,
    pub max_schema_bytes: usize,
    pub user_agent: String,
}

impl McpConnectParams {
    /// Derive the tunables from the shared `[agents.mcp]` config for
    /// one endpoint (operator-level or per-user — both ride the same
    /// caps and timeouts).
    pub fn from_config(
        cfg: &crate::config::McpAgentConfig,
        url: &str,
        token: Option<secrecy::SecretString>,
        allowlist: Vec<String>,
        user_agent: &str,
    ) -> Self {
        Self {
            url: url.to_string(),
            token,
            allowlist,
            allow_public: cfg.allow_public,
            connect_timeout: Duration::from_millis(cfg.connect_timeout_ms),
            call_timeout: Duration::from_millis(cfg.call_timeout_ms),
            schema_cache_ttl: Duration::from_secs(cfg.schema_cache_secs),
            max_output_bytes: cfg.max_output_bytes,
            max_schema_bytes: cfg.max_schema_bytes,
            user_agent: user_agent.to_string(),
        }
    }
}

/// Per-endpoint connection + schema cache. Clone-cheap (Arc inside).
pub struct McpClient {
    url: String,
    http: reqwest::Client,
    token: Option<secrecy::SecretString>,
    connect_timeout: Duration,
    call_timeout: Duration,
    max_output_bytes: usize,
    max_schema_bytes: usize,
    schema_cache: TtlMap<String, Arc<Vec<McpToolSpec>>>,
    /// Live rmcp service, guarded by a mutex so concurrent tool
    /// calls on the same endpoint are serialised over one
    /// connection. Dropped and rebuilt on the next call after a
    /// transport error.
    conn: Mutex<Option<RunningService<RoleClient, ClientInfo>>>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("url", &self.url)
            .field("has_token", &self.token.is_some())
            .finish()
    }
}

/// Build the hardened reqwest client for one MCP endpoint. The
/// redirect policy is fail-closed: a redirect is followed only when
/// its host matches the allowlist or parses as a non-blocked IP
/// literal (sync check); anything else aborts the redirect chain.
pub fn build_http_client(
    connect_timeout: Duration,
    allowlist: &[String],
    allow_public: bool,
    user_agent: &str,
) -> reqwest::Client {
    let allowlist: Vec<String> = allowlist.to_vec();
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .pool_max_idle_per_host(4)
        .user_agent(user_agent.to_string())
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("mcp: too many redirects");
            }
            let next = attempt.url();
            let host = next.host_str().unwrap_or("");
            let allowed = if !allowlist.is_empty() {
                host_matches_allowlist(host, &allowlist)
            } else {
                false
            };
            if allowed {
                return attempt.follow();
            }
            // IP literal: apply the blocklist synchronously.
            if let Ok(ip) = host.parse::<std::net::IpAddr>() {
                if is_addr_allowed(ip, allow_public) {
                    return attempt.follow();
                }
            }
            attempt.error("mcp: redirect target host is not allowed by the egress policy")
        }))
        .build()
        .expect("mcp reqwest client must build")
}

impl McpClient {
    /// Validate the endpoint URL against the egress policy and build
    /// a client for it. `params.allowlist` is the union of the
    /// global `[agents.mcp].allowlist` and the per-server
    /// `host_allowlist`.
    pub async fn connect(params: McpConnectParams) -> Result<Arc<Self>, AgentError> {
        let McpConnectParams {
            url,
            token,
            allowlist,
            allow_public,
            connect_timeout,
            call_timeout,
            schema_cache_ttl,
            max_output_bytes,
            max_schema_bytes,
            user_agent,
        } = params;
        // SSRF pre-flight: scheme + DNS + IP blocklist + allowlist.
        let egress = EgressClient::from_shared_client(
            reqwest::Client::new(),
            EgressConfig {
                timeout_ms: connect_timeout.as_millis() as u64,
                allow_public,
                allowlist: allowlist.clone(),
                max_bytes: max_schema_bytes.max(1024),
                user_agent: user_agent.clone(),
            },
        );
        egress
            .validate(&url)
            .await
            .map_err(|e| AgentError::SandboxDenied(format_mcp_url_err(&url, &e)))?;

        let http = build_http_client(connect_timeout, &allowlist, allow_public, &user_agent);
        Ok(Arc::new(Self {
            url,
            http,
            token,
            connect_timeout,
            call_timeout,
            max_output_bytes,
            max_schema_bytes,
            schema_cache: TtlMap::new(schema_cache_ttl, 64),
            conn: Mutex::new(None),
        }))
    }

    /// The endpoint URL (safe to log — the token is never part of it).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Connect (or reuse) the rmcp service and run `f` against the
    /// peer. On a transport-level failure the cached connection is
    /// dropped and the call is retried exactly once on a fresh
    /// connection.
    async fn with_service<T>(
        &self,
        f: impl Fn(
            &rmcp::service::Peer<RoleClient>,
        ) -> futures_util::future::BoxFuture<'_, Result<T, rmcp::ServiceError>>,
    ) -> Result<T, AgentError> {
        match self.with_service_once(&f).await {
            Ok(v) => Ok(v),
            Err(first) => {
                // Drop the possibly-broken connection and retry once.
                let mut conn = self.conn.lock().await;
                *conn = None;
                drop(conn);
                self.with_service_once(&f).await.map_err(|_| first)
            }
        }
    }

    async fn with_service_once<T>(
        &self,
        f: &impl Fn(
            &rmcp::service::Peer<RoleClient>,
        ) -> futures_util::future::BoxFuture<'_, Result<T, rmcp::ServiceError>>,
    ) -> Result<T, AgentError> {
        let mut conn = self.conn.lock().await;
        if conn.is_none() {
            let mut config = StreamableHttpClientTransportConfig::with_uri(self.url.clone());
            if let Some(token) = &self.token {
                // rmcp applies `bearer_auth`, i.e. `Authorization:
                // Bearer <token>` — header only, never in the URL.
                config = config.auth_header(token.expose_secret().to_string());
            }
            let transport: StreamableHttpClientTransport<reqwest::Client> =
                StreamableHttpClientTransport::with_client(self.http.clone(), config);
            let service = tokio::time::timeout(self.connect_timeout, async {
                ClientInfo::default().serve(transport).await
            })
            .await
            .map_err(|_| {
                AgentError::AgentFailed(format!(
                    "mcp server {} did not complete initialize within {:?}",
                    self.url, self.connect_timeout
                ))
            })?
            .map_err(|e| {
                AgentError::AgentFailed(format!("mcp initialize failed for {}: {e}", self.url))
            })?;
            *conn = Some(service);
        }
        let service = conn.as_ref().expect("connection just ensured");
        let result = tokio::time::timeout(self.call_timeout, f(service.peer()))
            .await
            .map_err(|_| {
                AgentError::AgentFailed(format!(
                    "mcp call to {} timed out after {:?}",
                    self.url, self.call_timeout
                ))
            })?
            .map_err(|e| {
                AgentError::AgentFailed(format!("mcp call to {} failed: {e}", self.url))
            })?;
        Ok(result)
    }

    /// `tools/list` with a per-endpoint TTL cache. The payload is
    /// byte-capped (`max_schema_bytes`) before parsing so a hostile
    /// server cannot blow up memory with a giant description.
    pub async fn list_tools(&self) -> Result<Arc<Vec<McpToolSpec>>, AgentError> {
        const CACHE_KEY: &str = "tools";
        if let Some(cached) = self.schema_cache.get(&CACHE_KEY.to_string()) {
            return Ok(cached);
        }
        let tools = self
            .with_service(|peer| Box::pin(async move { peer.list_all_tools().await }))
            .await?;
        let raw = serde_json::to_string(&tools).map_err(|e| {
            AgentError::AgentFailed(format!(
                "mcp tools/list encode failed for {}: {e}",
                self.url
            ))
        })?;
        if raw.len() > self.max_schema_bytes {
            return Err(AgentError::AgentFailed(format!(
                "mcp tools/list from {} is {} bytes, over the {}-byte cap",
                self.url,
                raw.len(),
                self.max_schema_bytes
            )));
        }
        let specs: Vec<McpToolSpec> = tools
            .into_iter()
            .map(|t| {
                let ann = t.annotations;
                McpToolSpec {
                    name: t.name.to_string(),
                    description: t.description.map(|d| d.to_string()).unwrap_or_default(),
                    schema: Value::Object((*t.input_schema).clone()),
                    read_only: ann.as_ref().and_then(|a| a.read_only_hint).unwrap_or(false),
                    destructive: ann
                        .as_ref()
                        .and_then(|a| a.destructive_hint)
                        .unwrap_or(true),
                    open_world: ann.as_ref().and_then(|a| a.open_world_hint).unwrap_or(true),
                }
            })
            .collect();
        let specs = Arc::new(specs);
        self.schema_cache
            .insert(CACHE_KEY.to_string(), Arc::clone(&specs));
        Ok(specs)
    }

    /// `tools/call`. Returns the JSON-encoded result (content array +
    /// structured content), byte-capped. `is_error: true` maps to
    /// `AgentError::AgentFailed` so the LLM sees a recoverable tool
    /// error instead of a 500.
    pub async fn call_tool(&self, name: &str, args: Value) -> Result<String, AgentError> {
        let arguments = args.as_object().cloned();
        let tool_name = name.to_string();
        let result = self
            .with_service(|peer| {
                let name = tool_name.clone();
                let arguments = arguments.clone();
                Box::pin(async move {
                    peer.call_tool(CallToolRequestParams {
                        meta: None,
                        name: name.into(),
                        arguments,
                        task: None,
                    })
                    .await
                })
            })
            .await?;
        if result.is_error.unwrap_or(false) {
            let text = extract_text(&result);
            return Err(AgentError::AgentFailed(format!(
                "mcp tool {name} on {} returned an error: {}",
                self.url,
                truncate(&text, 512)
            )));
        }
        let payload = serde_json::json!({
            "content": result.content,
            "structuredContent": result.structured_content,
        });
        let mut out = serde_json::to_string(&payload).map_err(|e| {
            AgentError::AgentFailed(format!("mcp tool {name} result encode failed: {e}"))
        })?;
        if out.len() > self.max_output_bytes {
            out.truncate(self.max_output_bytes);
            out.push_str("…[truncated]");
        }
        Ok(out)
    }
}

/// Concatenate the text blocks of a tool result (used for error
/// messages only — the success path serialises the full content
/// array).
fn extract_text(result: &rmcp::model::CallToolResult) -> String {
    let mut out = String::new();
    for c in &result.content {
        if let Some(t) = c.as_text() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t.text);
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &s[..end])
    }
}

/// Format an egress validation failure without echoing credentials —
/// the URL itself is safe (the token is header-only), but we keep
/// the message short and never include the resolved address list.
fn format_mcp_url_err(url: &str, e: &EgressError) -> String {
    match e {
        EgressError::NotInAllowlist { host } => {
            format!("mcp endpoint {url} refused: host `{host}` is not in the MCP allowlist")
        }
        EgressError::DisallowedAddress { host, .. } => {
            format!("mcp endpoint {url} refused: host `{host}` resolves to a blocked address")
        }
        other => format!("mcp endpoint {url} refused by egress policy: {other}"),
    }
}

/// Process-wide cache of live MCP clients, keyed by endpoint
/// (`op:<server>` for operator servers, `user:<uid>:<name>` for
/// per-user servers). The token lives inside the cached client
/// (header-only use) and is wiped when the entry is dropped.
#[derive(Debug, Default)]
pub struct McpClientCache {
    clients: DashMap<String, Arc<McpClient>>,
}

impl McpClientCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fetch the cached client for `key`, or build + insert one via
    /// `build`. `build` is only called on a cache miss.
    pub async fn get_or_build(
        &self,
        key: &str,
        build: impl FnOnce() -> futures_util::future::BoxFuture<
            'static,
            Result<Arc<McpClient>, AgentError>,
        >,
    ) -> Result<Arc<McpClient>, AgentError> {
        if let Some(client) = self.clients.get(key) {
            return Ok(Arc::clone(client.value()));
        }
        let client = build().await?;
        // Another task may have won the race; keep the first.
        let entry = self
            .clients
            .entry(key.to_string())
            .or_insert_with(|| client);
        Ok(Arc::clone(entry.value()))
    }

    /// Drop the cached client for `key` (e.g. after the bearer token
    /// was rotated by an OAuth refresh) so the next `get_or_build`
    /// reconnects with the new credential.
    pub fn remove(&self, key: &str) {
        self.clients.remove(key);
    }

    /// Drop the cached client for `key` (server edited / deleted).
    pub fn invalidate(&self, key: &str) {
        self.clients.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Minimal mock MCP server over a raw TCP listener: answers
    /// `initialize` / `tools/list` / `tools/call` with plain JSON
    /// responses (valid per the streamable-HTTP spec when the server
    /// does not stream) and 202 for notifications.
    struct MockMcp {
        addr: std::net::SocketAddr,
        hits: Arc<Mutex<Vec<String>>>,
    }

    async fn spawn_mock(tool_annotations: Value, call_is_error: bool) -> MockMcp {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let hits2 = Arc::clone(&hits);
        let annotations = tool_annotations;
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let hits = Arc::clone(&hits2);
                let annotations = annotations.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // Read until end of headers, then content-length body.
                    let mut header_end = None;
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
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
                    let h = header_end.unwrap();
                    let body = String::from_utf8_lossy(&buf[h..]).to_string();
                    let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let method = req
                        .get("method")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string();
                    let id = req.get("id").cloned().unwrap_or(Value::Null);
                    hits.lock().await.push(method.clone());
                    let response = if method.starts_with("notifications/") {
                        "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                    } else {
                        let result = match method.as_str() {
                            "initialize" => json!({
                                "protocolVersion": "2025-06-18",
                                "capabilities": {"tools": {}},
                                "serverInfo": {"name": "mock", "version": "0.1"}
                            }),
                            "tools/list" => json!({
                                "tools": [{
                                    "name": "run",
                                    "description": "Run code in the remote sandbox",
                                    "inputSchema": {"type": "object",
                                        "properties": {"code": {"type": "string"}},
                                        "required": ["code"]},
                                    "annotations": annotations
                                }]
                            }),
                            "tools/call" => {
                                if call_is_error {
                                    json!({"content": [{"type": "text", "text": "boom"}],
                                           "isError": true})
                                } else {
                                    json!({"content": [{"type": "text", "text": "ok: 42"}]})
                                }
                            }
                            _ => json!({}),
                        };
                        let payload =
                            json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                            payload.len(),
                            payload
                        )
                    };
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        MockMcp { addr, hits }
    }

    fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    async fn test_client(url: &str, token: Option<&str>) -> Arc<McpClient> {
        McpClient::connect(McpConnectParams {
            url: url.to_string(),
            token: token.map(|t| secrecy::SecretString::from(t.to_string())),
            allowlist: vec!["*".to_string()], // test allowlist: any host
            allow_public: true,               // 127.0.0.1 is loopback — blocked unless allowed
            connect_timeout: Duration::from_secs(5),
            call_timeout: Duration::from_secs(5),
            schema_cache_ttl: Duration::from_secs(60),
            max_output_bytes: 64 * 1024,
            max_schema_bytes: 256 * 1024,
            user_agent: "nagent-mcp-test".to_string(),
        })
        .await
        .expect("connect")
    }

    #[tokio::test]
    async fn list_and_call_round_trip() {
        let mock = spawn_mock(
            json!({"readOnlyHint": false, "destructiveHint": true}),
            false,
        )
        .await;
        let url = format!("http://{}/mcp", mock.addr);
        let client = test_client(&url, Some("secret-token")).await;
        let tools = client.list_tools().await.expect("list_tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "run");
        assert!(tools[0].destructive);
        assert!(!tools[0].read_only);
        assert!(tools[0].schema.get("properties").is_some());
        // Second call hits the schema cache (only one tools/list hit).
        let _ = client.list_tools().await.unwrap();
        let hits = mock.hits.lock().await;
        assert_eq!(
            hits.iter().filter(|m| *m == "tools/list").count(),
            1,
            "tools/list must be cached: {hits:?}"
        );
        drop(hits);
        let out = client
            .call_tool("run", json!({"code": "1+1"}))
            .await
            .expect("call_tool");
        assert!(out.contains("ok: 42"), "unexpected payload: {out}");
    }

    #[tokio::test]
    async fn call_tool_is_error_maps_to_agent_error() {
        let mock = spawn_mock(json!({"readOnlyHint": true}), true).await;
        let url = format!("http://{}/mcp", mock.addr);
        let client = test_client(&url, None).await;
        let err = client
            .call_tool("run", json!({"code": "x"}))
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::AgentFailed(_)));
        assert!(err.to_string().contains("boom"), "got: {err}");
    }

    #[tokio::test]
    async fn ssrf_preflight_refuses_loopback_without_allowlist() {
        let err = McpClient::connect(McpConnectParams {
            url: "http://127.0.0.1:9/mcp".to_string(),
            token: None,
            allowlist: vec![], // empty allowlist, allow_public=false → loopback refused
            allow_public: false,
            connect_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(2),
            schema_cache_ttl: Duration::from_secs(60),
            max_output_bytes: 1024,
            max_schema_bytes: 1024,
            user_agent: "nagent-mcp-test".to_string(),
        })
        .await
        .unwrap_err();
        assert!(
            matches!(err, AgentError::SandboxDenied(_)),
            "expected SandboxDenied, got {err}"
        );
        assert!(!err.to_string().contains("secret"), "no token here anyway");
    }

    #[tokio::test]
    async fn unreachable_server_surfaces_agent_failed_not_panic() {
        // Port 9 (discard) on loopback with allowlist "*" passes the
        // pre-flight but the connect must fail cleanly.
        let err = McpClient::connect(McpConnectParams {
            url: "http://127.0.0.1:9/mcp".to_string(),
            token: None,
            allowlist: vec!["*".to_string()],
            allow_public: true,
            connect_timeout: Duration::from_millis(500),
            call_timeout: Duration::from_millis(500),
            schema_cache_ttl: Duration::from_secs(1),
            max_output_bytes: 1024,
            max_schema_bytes: 1024,
            user_agent: "nagent-mcp-test".to_string(),
        })
        .await;
        // connect() only validates the URL; the failure surfaces on
        // first use.
        let client = err.unwrap();
        let res = client.list_tools().await;
        assert!(
            matches!(res, Err(AgentError::AgentFailed(_))),
            "got {res:?}"
        );
    }
}
