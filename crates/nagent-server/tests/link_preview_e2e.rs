//! End-to-end tests for `POST /api/chat/link-preview` — the dedicated
//! replacement for the removed generic `POST /v1/agents/{name}/invoke`
//! route (AGENTS.md §9): auth gating, input validation, 404 when no
//! agent registry is wired, and a happy path against a loopback
//! fixture server.

#![cfg(feature = "web-agent")]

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

// `build_registry` installs process-wide OnceLock slots that panic on
// a second call, so the registry is built exactly once per test binary
// (same pattern as `shared_registry` in tests/agents.rs).
fn shared_registry() -> nagent_server::agents::AgentRegistry {
    static REGISTRY: std::sync::OnceLock<nagent_server::agents::AgentRegistry> =
        std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| {
            let mut agent_cfg = nagent_server::config::AgentConfig::default();
            agent_cfg.web_fetch.allow_public = true;
            agent_cfg.web_fetch.allowlist = vec!["*".into()];
            nagent_server::agents::build_registry(&agent_cfg, None, None, None, None)
        })
        .clone()
}

async fn boot(with_agents: bool) -> Harness {
    let store = temp_store("lp_e2e").await;
    let user = store
        .admin()
        .users
        .create("lp@example.com", "LP", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("session");
    let bearer = format!("Bearer {}", session.plaintext_token.clone().expect("token"));

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:lp_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    if with_agents {
        builder = builder.with_agents(shared_registry());
    }
    let state = builder.with_auth(store).build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::link_preview::build_link_preview_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    Harness { app, bearer }
}

async fn post(
    h: &Harness,
    uri: &str,
    bearer: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder()
        .method("POST")
        .uri(uri)
        .header(axum::http::header::CONTENT_TYPE, "application/json");
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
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

async fn spawn_preview_page() -> String {
    let html = concat!(
        "<!doctype html><html><head>",
        "<title>Fallback Title</title>",
        "<meta property=\"og:title\" content=\"Hello Preview\"/>",
        "<meta property=\"og:description\" content=\"A test page\"/>",
        "<meta property=\"og:site_name\" content=\"TestSite\"/>",
        "</head><body>hi</body></html>"
    );
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(move || async move { axum::response::Html(html.to_string()) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/")
}

#[tokio::test]
async fn unauthenticated_is_401() {
    let h = boot(true).await;
    let (status, _body) = post(
        &h,
        "/api/chat/link-preview",
        None,
        r#"{"url":"https://example.com/"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn no_agent_registry_is_404() {
    let h = boot(false).await;
    let (status, _body) = post(
        &h,
        "/api/chat/link-preview",
        Some(&h.bearer),
        r#"{"url":"https://example.com/"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_http_scheme_is_400() {
    let h = boot(true).await;
    let (status, _body) = post(
        &h,
        "/api/chat/link-preview",
        Some(&h.bearer),
        r#"{"url":"ftp://example.com/x"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn oversized_url_is_400() {
    let h = boot(true).await;
    let url = format!("https://example.com/{}", "x".repeat(4096));
    let body = serde_json::json!({ "url": url }).to_string();
    let (status, _body) = post(&h, "/api/chat/link-preview", Some(&h.bearer), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn happy_path_returns_preview_object() {
    let h = boot(true).await;
    let page_url = spawn_preview_page().await;
    let body = serde_json::json!({ "url": page_url }).to_string();
    let (status, preview) = post(&h, "/api/chat/link-preview", Some(&h.bearer), &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["title"], "Hello Preview");
    assert_eq!(preview["description"], "A test page");
    assert_eq!(preview["site_name"], "TestSite");
    assert_eq!(preview["url"], page_url);
    assert_eq!(preview["status"], 200);
}
