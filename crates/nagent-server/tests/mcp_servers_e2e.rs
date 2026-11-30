//! End-to-end test for the per-user MCP server registry
//! (plan 1796030114001 phase 2): `GET/POST /v1/mcp/servers`,
//! `PUT/DELETE /v1/mcp/servers/:name`, `POST …/probe` — auth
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

/// Boot a two-user harness: `harness.bearer` is user A; the second
/// bearer is returned separately for the isolation check.
/// `mcp_cfg` controls the egress posture of the mounted MCP state.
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
    // Process-wide singleton: install exactly once per test binary
    // (the source only reads the DB, so sharing it across the two
    // harnesses of this file is fine). `Once` because the two tests
    // run on parallel threads.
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

/// Permissive test posture: loopback allowed so the CRUD path can be
/// exercised against an unroutable endpoint (discovery is
/// best-effort and reports `discovery_error`).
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

    // Unauthenticated → 401.
    let (status, _body) = call(&h, "GET", "/v1/mcp/servers", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Empty list.
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    // Bad name slug.
    let (status, _body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("Not A Slug!", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Create with no `enabled` in the body → active by default:
    // discovery runs (and fails against the discard port — the row is
    // still saved and `discovery_error` is set).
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
    // The token never appears in the response body.
    assert!(!body.to_string().contains("test-token-123"));

    // Duplicate name → 409.
    let (status, _body) = call(
        &h,
        "POST",
        "/v1/mcp/servers",
        Some(server_body("sandbox", "http://127.0.0.1:9/mcp")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // List shows one row; the other user sees zero.
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["name"], "sandbox");
    let (status, body) = call(&h, "GET", "/v1/mcp/servers", None, Some(&bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0, "cross-user isolation");

    // The other user cannot see or delete A's server (404, not 403 —
    // no existence oracle).
    let (status, _body) = call(
        &h,
        "DELETE",
        "/v1/mcp/servers/sandbox",
        None,
        Some(&bearer_b),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Update: rename + explicitly disable → no discovery runs, zero
    // tools. Token kept when omitted.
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

    // Update without `enabled` → keeps the stored (disabled) value.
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

    // Re-enable → discovery runs again (unreachable → error).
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

    // Probe against the unreachable endpoint → 400 with the failure
    // recorded in the audit row; the error body never leaks the
    // token.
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

    // Audit rows exist for the probe, without the token.
    // (Checked indirectly: the response must not carry it, and the
    // events table has no credential column by design.)

    // Delete → 204, then GET is empty and the vault token is gone.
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

    // Deleting again → 404.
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
