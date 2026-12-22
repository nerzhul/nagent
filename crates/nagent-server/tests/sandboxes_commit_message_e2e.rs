//! End-to-end tests for the LLM commit-message draft route:
//! `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/commit-message`.
//!
//! The LLM itself is not exercised here (the test config wires no
//! provider); what is pinned is the security posture: the auth gate,
//! CSRF enforcement on the mutating verb (cookie-authenticated; the
//! bearer path is exempt by design), and a caller-safe 500 when no
//! LLM is wired — the worktree diff never enters an error path
//! (AGENTS.md §6).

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
    cookie: String,
    csrf: String,
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_commit_message_e2e").await;
    let user = store
        .admin()
        .users
        .create("cmsg@example.com", "C", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("session");
    let bearer = format!("Bearer {}", session.plaintext_token.clone().expect("token"));
    let cookie = format!(
        "nagent_session={}",
        session.plaintext_token.clone().expect("token")
    );

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:sandboxes_commit_message_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        let base_dir = std::env::temp_dir().join(format!("nagent-cmsg-e2e-{}", Uuid::new_v4()));
        // `build_sandboxes_state` canonicalises the base dir, which
        // fails on a path that does not exist on disk.
        std::fs::create_dir_all(&base_dir).expect("base_dir");
        cfg.sandboxes.base_dir = Some(base_dir);
    }
    let state = builder.with_auth(store).build();
    let app = nagent_server::http::build_router(state).layer(axum::Extension(
        axum::extract::ConnectInfo::<std::net::SocketAddr>(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))),
    ));
    Harness {
        app,
        bearer,
        cookie,
        csrf: session.csrf_token.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    csrf: Option<&str>,
) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    if let Some(c) = cookie {
        builder = builder.header(axum::http::header::COOKIE, c);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn draft_uri() -> String {
    format!(
        "/api/sandboxes/{}/chat-worktrees/{}/commit-message",
        Uuid::new_v4(),
        Uuid::new_v4()
    )
}

#[tokio::test]
async fn auth_required() {
    let h = boot().await;
    let (status, _body) = call(&h, "POST", &draft_uri(), None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn csrf_required_on_cookie_auth() {
    let h = boot().await;
    let uri = draft_uri();
    // Cookie auth without the CSRF header is refused (403 — the same
    // shape as every other mutating route on the protected subtree).
    let (status, _body) = call(&h, "POST", &uri, None, Some(&h.cookie), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // With the header the request reaches the handler (and fails on
    // the unwired LLM below, not on CSRF).
    let (status, _body) = call(&h, "POST", &uri, None, Some(&h.cookie), Some(&h.csrf)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn unwired_llm_is_caller_safe() {
    let h = boot().await;
    // No provider in the test config: the route answers 500 with the
    // generic internal message — never the diff, never a credential.
    let (status, body) = call(&h, "POST", &draft_uri(), Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body, "internal server error");
}
