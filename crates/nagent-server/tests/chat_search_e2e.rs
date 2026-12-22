//! End-to-end tests for the cross-session message search
//! (`GET /v1/chat/search/messages`, plan 1798000000001 S4): the
//! result shape, the user-scope ownership gate, the empty-query
//! rejection and the LIKE metacharacter escaping.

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
    bearer_a: String,
    bearer_b: String,
    csrf_a: String,
}

async fn boot() -> Harness {
    let store = temp_store("chat_search_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-search@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-search@example.com", "B", "local", Some(b"hash"))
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

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:chat_search_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let sessions = nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions);
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::documents::routes::build_chat_session_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    Harness {
        app,
        bearer_a,
        bearer_b,
        csrf_a: session_a.csrf_token.clone(),
    }
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    csrf: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    let payload = match body {
        Some(v) => {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn mint_session(h: &Harness, bearer: &str, csrf: &str) -> Uuid {
    let (status, body) = call(
        h,
        "POST",
        "/v1/chat/session",
        Some(bearer),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mint failed: {body}");
    serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn append_message(h: &Harness, session: Uuid, bearer: &str, csrf: &str, content: &str) {
    let (status, body) = call(
        h,
        "POST",
        &format!("/v1/chat/session/{session}/messages"),
        Some(bearer),
        Some(csrf),
        Some(serde_json::json!({ "role": "user", "content": content })),
    )
    .await;
    assert!(status.is_success(), "append failed: {status} {body}");
}

#[tokio::test]
async fn cross_session_search_finds_messages_across_sessions() {
    let h = boot().await;
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let sid_b = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    append_message(&h, sid_a, &h.bearer_a, &h.csrf_a, "needle-xyz content").await;
    append_message(&h, sid_b, &h.bearer_a, &h.csrf_a, "unrelated content").await;

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/search/messages?q=needle-xyz",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search failed: {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let data = parsed["data"].as_array().unwrap();
    assert_eq!(data.len(), 1, "exactly one match expected: {body}");
    assert_eq!(data[0]["session_id"].as_str().unwrap(), sid_a.to_string());
    assert!(data[0]["snippet"].as_str().unwrap().contains("needle-xyz"));
    assert!(!data[0]["session_title"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn cross_session_search_is_user_scoped() {
    let h = boot().await;
    let sid = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    append_message(&h, sid, &h.bearer_a, &h.csrf_a, "secret-abc").await;

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/search/messages?q=secret-abc",
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "foreign search must not error: {body}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(parsed["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn cross_session_search_rejects_empty_query() {
    let h = boot().await;
    let (status, _) = call(
        &h,
        "GET",
        "/v1/chat/search/messages?q=%20%20",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cross_session_search_escapes_like_metacharacters() {
    let h = boot().await;
    let sid = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    append_message(&h, sid, &h.bearer_a, &h.csrf_a, "100% sure").await;
    append_message(&h, sid, &h.bearer_a, &h.csrf_a, "plain text").await;

    // An unescaped `_` would match every row (single-char wildcard);
    // escaped it is a literal underscore and only matches as such.
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/search/messages?q=_",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        parsed["data"].as_array().unwrap().is_empty(),
        "a bare _ must not act as a wildcard: {body}"
    );

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/search/messages?q=100%25",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["data"].as_array().unwrap().len(), 1, "{body}");
}
