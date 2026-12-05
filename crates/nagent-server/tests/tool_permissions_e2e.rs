//! End-to-end test for the per-user permanent tool permissions
//! routes (plan 1796470390095): `GET /api/tool-permissions` and
//! `DELETE /api/tool-permissions/:tool_name` — auth gating, list,
//! revoke, 404 on unknown / cross-user names, slug validation, and
//! the `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS=false` kill-switch.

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

/// Boot a two-user harness: `harness.bearer` is user A; user B's
/// bearer is returned separately for the isolation check.
/// `kill_switch` toggles `config.llm.allow_permanent_tool_permissions`.
async fn boot_with(kill_switch: bool) -> (Harness, nagent_db::Db, Uuid, String) {
    let store = temp_store("tp_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-tp@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-tp@example.com", "B", "local", Some(b"hash"))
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
            "sqlite://file:tp_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    Arc::make_mut(&mut builder.config)
        .llm
        .allow_permanent_tool_permissions = !kill_switch;

    let state = builder.with_auth(store.clone()).build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::tool_permissions::routes::build_tool_permissions_router(state.clone())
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
    boot_with(false).await
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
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
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    (status, json)
}

#[tokio::test]
async fn list_revoke_and_isolation() {
    let (h, store, user_a, bearer_b) = boot().await;

    // Unauthenticated → 401.
    let (status, _body) = call(&h, "GET", "/api/tool-permissions", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Empty list for a fresh user.
    let (status, body) = call(&h, "GET", "/api/tool-permissions", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);

    // Grant two tools directly through the scoped repo (the chat-path
    // grant via `[APPROVE_PERMANENT:…]` is covered by the
    // permission.rs unit tests).
    assert!(
        store
            .for_user(user_a)
            .tool_permissions()
            .grant("web_fetch")
            .await
            .unwrap()
    );
    assert!(
        store
            .for_user(user_a)
            .tool_permissions()
            .grant("caldav_list_events")
            .await
            .unwrap()
    );

    // List shows both rows with the wire shape the Settings tab needs.
    let (status, body) = call(&h, "GET", "/api/tool-permissions", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    let names: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["tool_name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"web_fetch"));
    assert!(names.contains(&"caldav_list_events"));
    assert!(body["data"][0]["created_at"].as_str().is_some());
    assert!(body["data"][0]["id"].as_str().is_some());

    // Cross-user: user B sees nothing and cannot revoke A's grant.
    let (status, body) = call(&h, "GET", "/api/tool-permissions", Some(&bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, _body) = call(
        &h,
        "DELETE",
        "/api/tool-permissions/web_fetch",
        Some(&bearer_b),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        store
            .for_user(user_a)
            .tool_permissions()
            .has("web_fetch")
            .await
            .unwrap()
    );

    // Revoke as A → 204, then the row is gone (second DELETE → 404).
    let (status, _body) = call(
        &h,
        "DELETE",
        "/api/tool-permissions/web_fetch",
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _body) = call(
        &h,
        "DELETE",
        "/api/tool-permissions/web_fetch",
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        !store
            .for_user(user_a)
            .tool_permissions()
            .has("web_fetch")
            .await
            .unwrap()
    );

    // Invalid tool name in the path → 400 (never reaches the SQL).
    let (status, _body) = call(
        &h,
        "DELETE",
        "/api/tool-permissions/has%20space",
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn kill_switch_mounts_nothing() {
    let (h, store, user_a, _bearer_b) = boot_with(true).await;
    // Even with a grant row present, the kill-switch router is empty.
    assert!(
        store
            .for_user(user_a)
            .tool_permissions()
            .grant("web_fetch")
            .await
            .unwrap()
    );
    let (status, _body) = call(&h, "GET", "/api/tool-permissions", Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _body) = call(
        &h,
        "DELETE",
        "/api/tool-permissions/web_fetch",
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
