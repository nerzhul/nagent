//! End-to-end test for the notification center routes (N7):
//! `GET /api/notifications`, `POST /api/notifications/{id}/read` and
//! `POST /api/notifications/read-all` — auth gating, CSRF enforcement
//! on the mutating verbs (cookie-authenticated; the bearer path is
//! CSRF-exempt by design), the unread-first ordering, the badge count
//! and cross-user isolation (a foreign row is never leaked, never
//! readable — the `reminders` contract).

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

struct Peers {
    store: nagent_db::Db,
    user_a: Uuid,
    user_b: Uuid,
    bearer_b: String,
}

async fn boot() -> (Harness, Peers) {
    let store = temp_store("notifications_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-notify@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-notify@example.com", "B", "local", Some(b"hash"))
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
            "sqlite://file:notifications_e2e_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let state = builder.with_auth(store.clone()).build();
    assert!(
        state.notifications.is_some(),
        "the test builder wires the notification center — the state must be present"
    );
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::notifications::routes::build_notifications_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    (
        Harness {
            app,
            bearer: bearer_a,
            cookie: cookie_a,
            csrf: session_a.csrf_token.clone(),
        },
        Peers {
            store,
            user_a,
            user_b,
            bearer_b,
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

async fn seed_notification(
    store: &nagent_db::Db,
    user: Uuid,
    kind: &str,
    title: &str,
    body: &str,
) -> Uuid {
    let row = store
        .for_user(user)
        .notifications()
        .insert(nagent_db::types::NewNotification {
            kind: kind.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            source_id: None,
        })
        .await
        .expect("insert notification");
    row.id
}

#[tokio::test]
async fn auth_required() {
    let (h, _peers) = boot().await;
    let (status, _body) = call(&h, "GET", "/api/notifications", None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _body) = call(&h, "POST", "/api/notifications/read-all", None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn empty_for_new_user() {
    let (h, _peers) = boot().await;
    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 0);
    assert_eq!(body["unread"], 0);
}

#[tokio::test]
async fn list_and_mark_read_round_trip() {
    let (h, peers) = boot().await;

    let id = seed_notification(
        &peers.store,
        peers.user_a,
        "reminder",
        "Reminder",
        "call Alice",
    )
    .await;

    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], id.to_string());
    assert_eq!(rows[0]["kind"], "reminder");
    assert_eq!(rows[0]["title"], "Reminder");
    assert_eq!(rows[0]["body"], "call Alice");
    assert_eq!(rows[0]["read"], false);
    assert_eq!(body["unread"], 1);

    // Cookie auth + no CSRF header is refused (403 — the same shape
    // as every other mutating route on the protected subtree). The
    // bearer path is exempt by design, so the enforcement test uses
    // the cookie.
    let (status, _body) = call(
        &h,
        "POST",
        &format!("/api/notifications/{id}/read"),
        None,
        Some(&h.cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/notifications/{id}/read"),
        None,
        Some(&h.cookie),
        Some(&h.csrf),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);

    // The row flipped to read; the badge count dropped to zero.
    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows[0]["read"], true);
    assert_eq!(body["unread"], 0);

    // A second mark-read is a no-op (indistinguishable from foreign),
    // not an error.
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/notifications/{id}/read"),
        Some(&h.bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);

    // A malformed id is a 400.
    let (status, _body) = call(
        &h,
        "POST",
        "/api/notifications/not-a-uuid/read",
        Some(&h.bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unread_first_then_newest_ordering() {
    let (h, peers) = boot().await;

    // The seeds must land on distinct millisecond timestamps: the
    // list orders by `created_at DESC` and sub-millisecond ties have
    // no defined order.
    seed_notification(&peers.store, peers.user_a, "reminder", "old", "older").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let middle = seed_notification(&peers.store, peers.user_a, "reminder", "middle", "mid").await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    seed_notification(
        &peers.store,
        peers.user_a,
        "schedule_report",
        "new",
        "newest",
    )
    .await;

    // All three unread: newest first.
    let rows = {
        let (status, body) =
            call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
        assert_eq!(status, StatusCode::OK);
        body["data"].as_array().unwrap().clone()
    };
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["title"], "new");
    assert_eq!(rows[1]["title"], "middle");
    assert_eq!(rows[2]["title"], "old");

    // Mark the middle one read through the route.
    let (status, _body) = call(
        &h,
        "POST",
        &format!("/api/notifications/{middle}/read"),
        Some(&h.bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    // Unread rows first (newest first), then the read ones: "new" and
    // "old" stay unread, only "middle" flipped.
    assert_eq!(rows[0]["title"], "new");
    assert_eq!(rows[0]["read"], false);
    assert_eq!(rows[1]["title"], "old");
    assert_eq!(rows[1]["read"], false);
    assert_eq!(rows[2]["title"], "middle");
    assert_eq!(rows[2]["read"], true);
}

#[tokio::test]
async fn mark_all_read_flips_every_unread_row() {
    let (h, peers) = boot().await;

    seed_notification(&peers.store, peers.user_a, "reminder", "one", "1").await;
    seed_notification(&peers.store, peers.user_a, "schedule_report", "two", "2").await;

    let (status, body) = call(
        &h,
        "POST",
        "/api/notifications/read-all",
        Some(&h.bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["count"], 2);

    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unread"], 0);
    for row in body["data"].as_array().unwrap() {
        assert_eq!(row["read"], true);
    }

    // A second call finds nothing left to flip.
    let (status, body) = call(
        &h,
        "POST",
        "/api/notifications/read-all",
        Some(&h.bearer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn cross_user_isolation() {
    let (h, peers) = boot().await;

    let a_id = seed_notification(&peers.store, peers.user_a, "reminder", "alice", "a").await;
    seed_notification(&peers.store, peers.user_b, "reminder", "bob", "b").await;

    // User A sees only their own row.
    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], a_id.to_string());
    assert_eq!(body["unread"], 1);

    // User B cannot mark A's row read: the scoped UPDATE filters by
    // `user_id`, so the flip is indistinguishable from "not found".
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/notifications/{a_id}/read"),
        Some(&peers.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);

    // A's row stays unread.
    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unread"], 1);

    // B's read-all only flips B's rows.
    let (status, body) = call(
        &h,
        "POST",
        "/api/notifications/read-all",
        Some(&peers.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    let (status, body) = call(&h, "GET", "/api/notifications", Some(&h.bearer), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["unread"], 1);
}
