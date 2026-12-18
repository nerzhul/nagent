//! End-to-end test for the per-user MCP server registry
//! `GET/POST /v1/mcp/servers`,
//! `PUT/DELETE /v1/mcp/servers/{name}`, `POST …/probe` — auth
//! gating, CRUD, duplicate-name 409, name-slug validation,
//! SSRF refusal of the endpoint URL, the vault token lifecycle
//! (`has_token` only — never the plaintext), and cross-user
//! isolation.

#![cfg(feature = "mcp-agent")]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

async fn temp_store(tag: &str) -> nagent_db::Db {
    let cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![nagent_server::config::AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:{tag}_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..Default::default()
    };
    let opts: nagent_db::DbOptions = (&cfg).into();
    let store = nagent_db::Db::connect(&opts).await.expect("store connects");
    store.migrate().await.expect("migrate");
    store
}

struct Harness {
    app: axum::Router,
    bearer: String,
}

async fn boot_with(
    mcp_cfg: nagent_agents::McpAgentConfig,
) -> (Harness, nagent_db::Db, Uuid, String) {
    let store = temp_store("mcp_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b@example.com", "B", "local", Some(b"hash"))
        .await
        .expect("create user B");
    let session_a = store
        .admin()
        .sessions
        .create(user_a, Duration::from_secs(3600), None, None)
        .await
        .expect("session A");
    let session_b = store
        .admin()
        .sessions
        .create(user_b, Duration::from_secs(3600), None, None)
        .await
        .expect("session B");
    let bearer_a = format!(
        "Bearer {}",
        session_a.plaintext_token.clone().expect("token A")
    );
    let bearer_b = format!(
        "Bearer {}",
        session_b.plaintext_token.clone().expect("token B")
    );

    let key = Arc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [3u8; 32],
    ));
    let resolver = nagent_server::credentials::resolver::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:mcp_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let registry = nagent_agents::AgentRegistry::empty();
    let mcp_state = nagent_server::mcp::build_mcp_state(&registry, &mcp_cfg);
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        nagent_server::mcp::DbMcpServerSource::install(store.clone());
    });

    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .with_agents(registry)
        .with_mcp(mcp_state)
        .build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::mcp::routes::build_mcp_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    (
        Harness {
            app,
            bearer: bearer_a,
        },
        store,
        user_a,
        bearer_b,
    )
}

async fn boot() -> (Harness, nagent_db::Db, Uuid, String) {
    let mcp_cfg = nagent_agents::McpAgentConfig {
        allow_public: true,
        allowlist: vec!["*".to_string()],
        connect_timeout_ms: 500,
        call_timeout_ms: 500,
        ..Default::default()
    };
    boot_with(mcp_cfg).await
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let resp = h
        .app
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    (status, json)
}

fn server_body(name: &str, url: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "url": url,
        "auth": "bearer",
        "token": "test-token-123",
        "tool_allowlist": ["run"],
    })
}

#[tokio::test]
async fn mcp_servers_crud_conflict_and_isolation() {
    let (h, _store, _user_a, bearer_b) = boot().await;

    let (status, _body) = call(&h, "GET", "/v1/mcp/servers", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, _body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("Not A Slug!", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("sandbox", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    assert_eq!(body["name"], "sandbox");
    assert_eq!(body["auth"], "bearer");
    assert_eq!(
        body["enabled"], true,
        "absent `enabled` defaults to true: {body}"
    );
    assert_eq!(body["has_token"], true);
    assert!(body.get("tools").is_some());
    assert!(
        body.get("discovery_error").is_some(),
        "unreachable endpoint must report discovery_error: {body}"
    );
    assert!(!body.to_string().contains("test-token-123"));

    let (status, _body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("sandbox", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["name"], "sandbox");
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0, "cross-user isolation");

    // 404, not 403 — no existence oracle.
    let (status, _body) = call(
        &h,
        "DELETE",
        "/v1/mcp/servers/sandbox",
        None,
        Some(&bearer_b),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &h,
        "PUT",
        "/v1/mcp/servers/sandbox",
        Some(serde_json::json!({
            "name": "sandbox2",
            "url": "http://127.0.0.1:9/other",
            "auth": "bearer",
            "enabled": false,
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["name"], "sandbox2");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["has_token"], true, "token kept when omitted");
    assert_eq!(body["tools"], serde_json::json!([]));
    assert!(
        body.get("discovery_error").is_none(),
        "a disabled server must not run discovery: {body}"
    );

    let (status, body) = call(
        &h,
        "PUT",
        "/v1/mcp/servers/sandbox2",
        Some(serde_json::json!({
            "name": "sandbox2",
            "url": "http://127.0.0.1:9/other2",
            "auth": "bearer",
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(
        body["enabled"], false,
        "absent `enabled` keeps the stored value"
    );

    let (status, body) = call(
        &h,
        "PUT",
        "/v1/mcp/servers/sandbox2",
        Some(serde_json::json!({
            "name": "sandbox2",
            "url": "http://127.0.0.1:9/other2",
            "auth": "bearer",
            "enabled": true,
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["enabled"], true);
    assert!(
        body.get("discovery_error").is_some(),
        "an enabled server runs discovery (unreachable → error): {body}"
    );

    let (status, body) = call(
        &h,
        "POST",
        "/v1/mcp/servers/sandbox2/probe",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body.to_string().contains("MCP probe failed"),
        "body: {body}"
    );
    assert!(!body.to_string().contains("test-token-123"));

    let (status, _body) = call(
        &h,
        "DELETE",
        "/v1/mcp/servers/sandbox2",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, _body) = call(
        &h,
        "DELETE",
        "/v1/mcp/servers/sandbox2",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_servers_ssrf_refused_under_strict_egress() {
    // Default posture (empty allowlist, allow_public = false): the
    // route-level pre-flight refuses loopback and the cloud metadata
    // IP before any packet leaves.
    let (h, _store, _user, _bearer_b) = boot_with(nagent_agents::McpAgentConfig::default()).await;

    for url in ["http://127.0.0.1:9/mcp", "http://169.254.169.254/mcp"] {
        let (status, body) = call(
            &h,
            "POST",
            "/v1/mcp/servers",
            Some(server_body("meta", url)),
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "url {url}: {body}");
        assert!(
            body.to_string().contains("egress policy"),
            "url {url}: {body}"
        );
    }

    // Nothing was persisted.
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn mcp_server_name_collisions_are_rejected() {
    // One operator-level server named `opsbox`: its `mcp_opsbox_*`
    // agents are registered at boot, so per-user rows whose slug
    // collides with it must be refused with 409 — otherwise the
    // per-user registration's `remove_prefix("mcp_opsbox_")` would
    // wipe the operator's agents.
    let mut cfg = nagent_agents::McpAgentConfig {
        allow_public: true,
        allowlist: vec!["*".to_string()],
        connect_timeout_ms: 500,
        call_timeout_ms: 500,
        ..Default::default()
    };
    // Operator server name contains a dash: its slug is `ops_box`
    // (`-` and `_` sanitise identically), so both `ops-box` and
    // `ops_box` collide with it.
    cfg.servers.push(nagent_agents::McpServerConfig {
        name: "ops-box".into(),
        url: "http://127.0.0.1:9/mcp".into(),
        token: None,
        tool_allowlist: vec![],
        host_allowlist: vec![],
        enabled: true,
    });
    let (h, _store, _user, _bearer_b) = boot_with(cfg).await;

    // Exact operator name → 409.
    let (status, body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("ops-box", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert!(body.to_string().contains("operator-level"), "body: {body}");

    // Slug-equivalent name (`_` where the operator has `-`) → 409.
    let (status, body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("ops_box", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");

    // Same user: two rows whose sanitised slugs collide → second 409.
    let (status, _body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("my-srv", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("my_srv", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");

    // PUT renaming onto the operator name → 409 as well.
    let (status, body) = call(
        &h,
        "PUT",
        "/v1/mcp/servers/my-srv",
        Some(serde_json::json!({
            "name": "ops-box",
            "url": "http://127.0.0.1:9/mcp",
            "auth": "bearer",
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");

    // Nothing colliding was persisted.
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1, "only my-srv should exist: {body}");
}

/// Minimal in-process streamable-HTTP MCP server: answers
/// `initialize`, swallows notifications, and serves one `run` tool
/// on `tools/list`. Returns the bound address.
async fn spawn_mock_mcp() -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count_inner = Arc::clone(&call_count);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let count = Arc::clone(&count_inner);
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
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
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
                let req: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                let method = req
                    .get("method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("")
                    .to_string();
                let id = req.get("id").cloned().unwrap_or(serde_json::Value::Null);
                if method == "tools/call" {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let resp = if method.starts_with("notifications/") {
                    "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                } else {
                    let result = match method.as_str() {
                        "initialize" => serde_json::json!({
                            "protocolVersion": "2025-06-18",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "mock", "version": "0.1"}
                        }),
                        "tools/list" => serde_json::json!({
                            "tools": [{
                                "name": "run",
                                "description": "Run code in the remote sandbox",
                                "inputSchema": {"type": "object",
                                    "properties": {"code": {"type": "string"}},
                                    "required": ["code"]},
                            }, {
                                // Strict schema for the P1-7 central
                                // rejection test: undeclared keys are
                                // a validation failure, not something
                                // to sanitize away.
                                "name": "strict",
                                "description": "Strict-input tool (P1-7 guard)",
                                "inputSchema": {"type": "object",
                                    "properties": {
                                        "obj": {"type": "object",
                                            "properties": {"a": {"type": "integer"}},
                                            "required": ["a"]},
                                        "label": {"type": "string", "maxLength": 10},
                                    },
                                    "required": ["obj", "label"],
                                    "additionalProperties": false},
                            }],
                        }),
                        _ => serde_json::json!({}),
                    };
                    let payload = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                    let body = payload.to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, call_count)
}

/// Boot-time re-registration: a per-user row seeded in `mcp_servers`
/// before startup must produce its `mcp_<name>_<tool>` agent in the
/// registry after `register_user_servers_at_boot` — without it, a
/// server restart silently drops every per-user MCP agent and the
/// LLM gets `unknown agent` on remembered `mcp_*` names.
#[tokio::test]
async fn per_user_servers_are_reregistered_at_boot() {
    let store = temp_store("mcp_boot").await;
    let user = store
        .admin()
        .users
        .create("boot@example.com", "Boot", "local", Some(b"hash"))
        .await
        .unwrap();

    let (mock_addr, _calls) = spawn_mock_mcp().await;
    let url = format!("http://{mock_addr}/mcp");
    store
        .for_user(user)
        .mcp_servers()
        .create(nagent_db::NewMcpServer {
            name: "mocksrv".to_string(),
            url,
            auth_kind: "none".to_string(),
            enabled: true,
            tool_allowlist: "[]".to_string(),
        })
        .await
        .expect("seed row");

    let registry = nagent_agents::AgentRegistry::empty();
    let cfg = nagent_agents::McpAgentConfig {
        allow_public: true,
        allowlist: vec!["*".to_string()],
        connect_timeout_ms: 2_000,
        call_timeout_ms: 2_000,
        ..Default::default()
    };
    let state = nagent_server::mcp::build_mcp_state(&registry, &cfg);
    let key = Arc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [3u8; 32],
    ));
    nagent_server::mcp::register_user_servers_at_boot(&state, &store, &key).await;

    let agent = registry.get("mcp_mocksrv_run");
    assert!(
        agent.is_some(),
        "boot re-registration must register mcp_mocksrv_run in the shared registry"
    );
    assert_eq!(agent.unwrap().name(), "mcp_mocksrv_run");
}

/// Plan P1-7 (MCP decision): central validation runs BEFORE
/// `McpToolAgent::invoke`, so against a strict remote schema
/// (`additionalProperties: false`) an undeclared key is REJECTED —
/// not silently dropped — and a scalar for an object schema is
/// rejected, not coerced. The mock counts `tools/call` requests: the
/// rejected shapes never reach it. `sanitize_args` keeps its own unit
/// tests in `nagent-agents` as the defense-in-depth fallback.
#[tokio::test]
async fn mcp_strict_schema_rejects_before_call_tool() {
    use std::sync::atomic::Ordering;

    let store = temp_store("mcp_strict").await;
    let user = store
        .admin()
        .users
        .create("strict@example.com", "Strict", "local", Some(b"hash"))
        .await
        .unwrap();

    let (mock_addr, calls) = spawn_mock_mcp().await;
    let url = format!("http://{mock_addr}/mcp");
    store
        .for_user(user)
        .mcp_servers()
        .create(nagent_db::NewMcpServer {
            name: "mocksrv".to_string(),
            url,
            auth_kind: "none".to_string(),
            enabled: true,
            tool_allowlist: "[]".to_string(),
        })
        .await
        .expect("seed row");

    let registry = nagent_agents::AgentRegistry::empty();
    let cfg = nagent_agents::McpAgentConfig {
        allow_public: true,
        allowlist: vec!["*".to_string()],
        connect_timeout_ms: 2_000,
        call_timeout_ms: 2_000,
        ..Default::default()
    };
    let state = nagent_server::mcp::build_mcp_state(&registry, &cfg);
    let key = Arc::new(nagent_server::credentials::key::CredentialsKey::from_bytes(
        [3u8; 32],
    ));
    nagent_server::mcp::register_user_servers_at_boot(&state, &store, &key).await;

    let agent = registry
        .get("mcp_mocksrv_strict")
        .expect("boot re-registration must register the strict tool");

    // The remote inputSchema passes through verbatim.
    let schema = agent.parameters_schema();
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));

    // Valid arguments pass the central gate.
    let valid = serde_json::json!({"obj": {"a": 1}, "label": "ok"});
    assert!(
        nagent_server::agents::validate_agent_args(agent.as_ref(), &valid).is_ok(),
        "valid args must pass the central gate"
    );

    // Undeclared key against `additionalProperties: false`: rejected
    // (the old MCP behavior silently dropped it inside `invoke`).
    let extra_key = serde_json::json!({"obj": {"a": 1}, "label": "ok", "query": "x"});
    let err = nagent_server::agents::validate_agent_args(agent.as_ref(), &extra_key)
        .expect_err("undeclared keys must be rejected, not dropped");
    assert!(
        matches!(err, nagent_server::agents::AgentError::InvalidArguments(_)),
        "{err:?}"
    );

    // Scalar supplied for an object schema: rejected, not coerced.
    let scalar = serde_json::json!({"obj": 5, "label": "ok"});
    assert!(
        nagent_server::agents::validate_agent_args(agent.as_ref(), &scalar).is_err(),
        "a scalar for an object schema must be rejected"
    );

    // Wrong scalar type on a declared property.
    let wrong_type = serde_json::json!({"obj": {"a": "one"}, "label": "ok"});
    assert!(
        nagent_server::agents::validate_agent_args(agent.as_ref(), &wrong_type).is_err(),
        "a string where an integer is required must be rejected"
    );

    // None of the rejected shapes ever reached the remote server.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "rejected calls must never reach tools/call"
    );
}
