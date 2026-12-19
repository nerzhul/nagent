//! End-to-end test for the per-user skills CRUD routes (plan
//! 1796053196518 phase 1, the baseline migration): `GET/POST /api/skills`,
//! `PUT/DELETE /api/skills/{name}` — auth gating, CSRF enforcement on
//! the mutating verbs, CRUD, duplicate-name 409, slug / cap 400s,
//! and cross-user isolation (404, never a leak).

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

async fn boot() -> (Harness, nagent_db::Db, Uuid, String) {
    let store = temp_store("skills_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-skills@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-skills@example.com", "B", "local", Some(b"hash"))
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
    let cookie_a = format!(
        "nagent_session={}",
        session_a.plaintext_token.clone().expect("token A")
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:skills_e2e_app_{}?mode=memory&cache=shared",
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
    let app = nagent_server::skills::routes::build_skills_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    (
        Harness {
            app,
            bearer: bearer_a,
            cookie: cookie_a,
            csrf: session_a.csrf_token.clone(),
        },
        store,
        user_a,
        bearer_b,
    )
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    call_auth(h, method, uri, bearer, None, None, body).await
}

#[allow(clippy::too_many_arguments)]
async fn call_auth(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    csrf: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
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
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = if text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    };
    (status, json)
}

fn skill_body(name: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name,
        "description": format!("skill {name}"),
        "body": "# instructions\nDo the thing.",
        "enabled": true,
    })
}

#[tokio::test]
async fn auth_required_then_full_crud() {
    let (h, store, user_a, _bearer_b) = boot().await;

    let (status, _body) = call(&h, "GET", "/api/skills", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _body) = call(&h, "POST", "/api/skills", None, Some(skill_body("x"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(&h, "GET", "/api/skills", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, body) = call(
        &h,
        "POST",
        "/api/skills",
        Some(&h.bearer),
        Some(skill_body("pr-review")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "pr-review");
    assert_eq!(body["description"], "skill pr-review");
    assert_eq!(body["body"], "# instructions\nDo the thing.");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["position"], 0);

    let (status, _body) = call(
        &h,
        "POST",
        "/api/skills",
        Some(&h.bearer),
        Some(skill_body("pr-review")),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = call(
        &h,
        "POST",
        "/api/skills",
        Some(&h.bearer),
        Some(skill_body("second")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["position"], 1);

    let (status, body) = call(&h, "GET", "/api/skills", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    let names: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["pr-review", "second"]);

    let mut rename = skill_body("code-review");
    rename["body"] = serde_json::json!("# v2");
    rename["enabled"] = serde_json::json!(false);
    let (status, body) = call(
        &h,
        "PUT",
        "/api/skills/pr-review",
        Some(&h.bearer),
        Some(rename),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "code-review");
    assert_eq!(body["body"], "# v2");
    assert_eq!(body["enabled"], false);

    let (status, _body) = call(
        &h,
        "PUT",
        "/api/skills/missing",
        Some(&h.bearer),
        Some(skill_body("x")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let collide = skill_body("second");
    let (status, _body) = call(
        &h,
        "PUT",
        "/api/skills/code-review",
        Some(&h.bearer),
        Some(collide),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _body) = call(&h, "DELETE", "/api/skills/second", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _body) = call(&h, "DELETE", "/api/skills/second", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(store.for_user(user_a).skills().count().await.unwrap(), 1);
}

#[tokio::test]
async fn validation_400s() {
    let (h, _store, _user_a, _bearer_b) = boot().await;

    for bad in ["-lead", "Upper", "has space", ""] {
        let (status, _body) = call(
            &h,
            "POST",
            "/api/skills",
            Some(&h.bearer),
            Some(skill_body(bad)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "name {bad:?} must 400");
    }

    let mut big_body = skill_body("big-body");
    big_body["body"] = serde_json::json!("x".repeat(32 * 1024 + 1));
    let (status, _body) = call(&h, "POST", "/api/skills", Some(&h.bearer), Some(big_body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut big_desc = skill_body("big-desc");
    big_desc["description"] = serde_json::json!("x".repeat(513));
    let (status, _body) = call(&h, "POST", "/api/skills", Some(&h.bearer), Some(big_desc)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut empty = skill_body("empty-body");
    empty["body"] = serde_json::json!("");
    let (status, _body) = call(&h, "POST", "/api/skills", Some(&h.bearer), Some(empty)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cross_user_access_is_404() {
    let (h, _store, _user_a, bearer_b) = boot().await;

    let (status, _body) = call(
        &h,
        "POST",
        "/api/skills",
        Some(&h.bearer),
        Some(skill_body("mine")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = call(&h, "GET", "/api/skills", Some(&bearer_b), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, _body) = call(
        &h,
        "PUT",
        "/api/skills/mine",
        Some(&bearer_b),
        Some(skill_body("stolen")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _body) = call(&h, "DELETE", "/api/skills/mine", Some(&bearer_b), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(&h, "GET", "/api/skills", Some(&h.bearer), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["name"], "mine");
}

#[tokio::test]
async fn cookie_sessions_need_csrf_on_mutations() {
    let (h, _store, _user_a, _bearer_b) = boot().await;

    let (status, _body) =
        call_auth(&h, "GET", "/api/skills", None, Some(&h.cookie), None, None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _body) = call_auth(
        &h,
        "POST",
        "/api/skills",
        None,
        Some(&h.cookie),
        None,
        Some(skill_body("no-csrf")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = call_auth(
        &h,
        "POST",
        "/api/skills",
        None,
        Some(&h.cookie),
        Some(&h.csrf),
        Some(skill_body("with-csrf")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "with-csrf");

    let (status, _body) = call_auth(
        &h,
        "DELETE",
        "/api/skills/with-csrf",
        None,
        Some(&h.cookie),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _body) = call_auth(
        &h,
        "DELETE",
        "/api/skills/with-csrf",
        None,
        Some(&h.cookie),
        Some(&h.csrf),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
