//! End-to-end test for the L1 reminders / timers routes (consolidated
//! plan §3.1, migration `0041`): `GET /api/reminders`,
//! `POST /api/reminders/:id/cancel`, `GET /api/timers`,
//! `POST /api/timers/:id/cancel` — auth gating, CSRF enforcement on
//! the mutating verbs (cookie-authenticated; the bearer path is
//! CSRF-exempt by design), the indistinguishable-cancel contract, and
//! cross-user isolation (a foreign row is never leaked, never
//! cancellable).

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
    state: Arc<nagent_server::AppState>,
}

struct Peers {
    store: nagent_db::Db,
    user_a: Uuid,
    bearer_b: String,
    cookie_b: String,
}

async fn boot() -> (Harness, Peers) {
    let store = temp_store("reminders_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-reminders@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-reminders@example.com", "B", "local", Some(b"hash"))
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
    let cookie_b = format!(
        "nagent_session={}",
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
            "sqlite://file:reminders_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let state = builder.with_auth(store.clone()).build();
    assert!(
        state.reminders.is_some(),
        "the test config keeps [reminders] enabled — the state must be wired"
    );
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::reminders::routes::build_reminders_router(state.clone())
        .layer(auth_layer)
        .with_state(state.clone());

    (
        Harness {
            app,
            bearer: bearer_a,
            cookie: cookie_a,
            csrf: session_a.csrf_token.clone(),
            state,
        },
        Peers {
            store,
            user_a,
            bearer_b,
            cookie_b,
        },
    )
}

#[allow(clippy::too_many_arguments)]
async fn call(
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

async fn seed_reminder(store: &nagent_db::Db, user: Uuid, message: &str, in_hours: i64) -> Uuid {
    let row = store
        .for_user(user)
        .reminders()
        .create(nagent_db::types::NewReminder {
            message: message.to_string(),
            fire_at: chrono::Utc::now() + chrono::Duration::hours(in_hours),
        })
        .await
        .expect("create reminder");
    row.id
}

#[tokio::test]
async fn auth_required() {
    let (h, _peers) = boot().await;
    let (status, _body) = call(&h, "GET", "/api/reminders", None, None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _body) = call(&h, "GET", "/api/timers", None, None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn list_seed_cancel_round_trip() {
    let (h, peers) = boot().await;

    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders",
        Some(&h.bearer),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);

    let id = seed_reminder(&peers.store, peers.user_a, "call Alice", 1).await;

    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders",
        Some(&h.bearer),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], id.to_string());
    assert_eq!(rows[0]["message"], "call Alice");
    assert_eq!(rows[0]["status"], "pending");

    // Cookie auth + no CSRF header is refused (403 — the same shape
    // as every other mutating route on the protected subtree). The
    // bearer path is exempt by design (documented in
    // `auth::middleware::check_csrf`), so the enforcement test uses
    // the cookie.
    let (status, _body) = call(
        &h,
        "POST",
        &format!("/api/reminders/{id}/cancel"),
        None,
        Some(&h.cookie),
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/reminders/{id}/cancel"),
        None,
        Some(&h.cookie),
        Some(&h.csrf),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["cancelled"], true);

    // The cancelled row leaves the default list but stays in the
    // audit view.
    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders",
        Some(&h.bearer),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);
    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders?include_cancelled=true",
        Some(&h.bearer),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "cancelled");

    // A second cancel is a no-op, not an error.
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/reminders/{id}/cancel"),
        Some(&h.bearer),
        None,
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cancelled"], false);
}

#[tokio::test]
async fn malformed_id_is_400() {
    let (h, _peers) = boot().await;
    let (status, _body) = call(
        &h,
        "POST",
        "/api/reminders/not-a-uuid/cancel",
        Some(&h.bearer),
        None,
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cross_user_isolation() {
    let (h, peers) = boot().await;
    let id = seed_reminder(&peers.store, peers.user_a, "alice only", 1).await;

    // Bob's list never shows Alice's row.
    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders",
        Some(&peers.bearer_b),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);

    // Bob's cancel of Alice's row is indistinguishable from
    // "not found" — and Alice's row survives.
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/reminders/{id}/cancel"),
        Some(&peers.bearer_b),
        None,
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cancelled"], false);

    let (status, body) = call(
        &h,
        "GET",
        "/api/reminders",
        Some(&h.bearer),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "pending");

    // Bob's own cookie + Alice's CSRF token is refused (the token is
    // bound to the session that resolved the user).
    let (status, _body) = call(
        &h,
        "POST",
        &format!("/api/reminders/{id}/cancel"),
        None,
        Some(&peers.cookie_b),
        Some(&h.csrf),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn timers_round_trip_and_isolation() {
    let (h, peers) = boot().await;
    let reminders = h.state.reminders.as_ref().expect("reminders wired");

    nagent_agents::agents::TimerSource::set(
        reminders,
        peers.user_a,
        "pasta",
        chrono::Utc::now() + chrono::Duration::minutes(12),
    )
    .await
    .expect("timer set");

    let (status, body) = call(&h, "GET", "/api/timers", Some(&h.bearer), None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["message"], "pasta");
    let id = rows[0]["id"].as_str().unwrap().to_string();

    // Bob does not see Alice's timer and cannot cancel it.
    let (status, body) = call(
        &h,
        "GET",
        "/api/timers",
        Some(&peers.bearer_b),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/timers/{id}/cancel"),
        Some(&peers.bearer_b),
        None,
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cancelled"], false);

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/timers/{id}/cancel"),
        Some(&h.bearer),
        None,
        None,
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cancelled"], true);
    let (status, body) = call(&h, "GET", "/api/timers", Some(&h.bearer), None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn disabled_config_wires_no_state() {
    let cfg = nagent_server::config::RemindersConfig {
        enabled: false,
        ..Default::default()
    };
    let store = temp_store("reminders_e2e_off").await;
    assert!(nagent_server::reminders::build_reminders_state(&cfg, store).is_none());

    let cfg = nagent_server::config::RemindersConfig::default();
    let store = temp_store("reminders_e2e_on").await;
    assert!(nagent_server::reminders::build_reminders_state(&cfg, store).is_some());
}
