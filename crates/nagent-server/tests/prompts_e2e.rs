//! End-to-end tests for the saved-prompts HTTP surface
//! (plan 1795894436142): `GET/POST /api/prompts`,
//! `PUT/DELETE /api/prompts/:name` — auth gating, CRUD, duplicate-name
//! 409, name-slug validation, and cross-user isolation.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

async fn temp_store() -> nagent_db::Db {
    let cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![nagent_server::config::AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:prompts_e2e_{}?mode=memory&cache=shared",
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

async fn boot() -> (Harness, nagent_db::Db, Uuid) {
    let store = temp_store().await;
    let user_id = store
        .admin()
        .users
        .create("prompts@example.com", "Prompts", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create session");
    let bearer = format!(
        "Bearer {}",
        session.plaintext_token.clone().expect("plaintext token")
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:prompts_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let state = builder.with_auth(store.clone()).build();

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::prompts::routes::build_prompts_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    (Harness { app, bearer }, store, user_id)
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

fn prompt_body(name: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "description": format!("desc {name}"),
        "prompt": format!("Analyse {name} please"),
        "variables": ["repo"],
    })
}

#[tokio::test]
async fn prompts_crud_conflict_and_validation() {
    let (h, _store, _user) = boot().await;

    let (status, body) = call(&h, "GET", "/api/prompts", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(prompt_body("pr-review")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    assert_eq!(body["name"], "pr-review");
    assert_eq!(body["variables"][0], "repo");

    let (status, body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(prompt_body("pr-review")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "duplicate must 409, got {status} {body}"
    );

    let (status, _body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(prompt_body("Bad Name")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(serde_json::json!({"name": "x", "prompt": "", "variables": []})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty prompt must 400");

    let (status, _body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(serde_json::json!({"name": "x", "prompt": "p", "variables": "nope"})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "variables must be an array"
    );

    let (status, body) = call(&h, "GET", "/api/prompts", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);

    let (status, body) = call(
        &h,
        "PUT",
        "/api/prompts/pr-review",
        Some(prompt_body("pr-audit")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["name"], "pr-audit");

    let (status, _body) = call(
        &h,
        "PUT",
        "/api/prompts/does-not-exist",
        Some(prompt_body("ghost")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _body) = call(&h, "DELETE", "/api/prompts/pr-audit", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _body) = call(&h, "DELETE", "/api/prompts/pr-audit", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn prompts_require_auth_and_are_per_user() {
    let (h, store, user) = boot().await;

    let (status, _body) = call(&h, "GET", "/api/prompts", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _body) = call(
        &h,
        "POST",
        "/api/prompts",
        Some(prompt_body("mine")),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let other = store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"hash"))
        .await
        .expect("create other user");
    let other_session = store
        .admin()
        .sessions
        .create(other, Duration::from_secs(3600), None, None)
        .await
        .expect("create other session");
    let other_bearer = format!(
        "Bearer {}",
        other_session.plaintext_token.expect("plaintext")
    );

    let (status, body) = call(&h, "GET", "/api/prompts", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0, "other user must not see my prompts");

    let (status, _body) = call(&h, "DELETE", "/api/prompts/mine", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-user delete must 404");

    let (_status, body) = call(&h, "GET", "/api/prompts", None, Some(&h.bearer)).await;
    assert_eq!(body["count"], 1, "my prompt must still be there");
    let _ = user;
}
