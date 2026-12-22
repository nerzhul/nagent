//! End-to-end test for the unified audit center routes (X12):
//! `GET /api/audit`, `GET /api/audit/auth-events`,
//! `GET /api/audit/webhook-events`, `GET /api/audit/runs` and
//! `GET /api/audit/approvals` — auth gating, per-user scoping,
//! filters, response shape and the credential-free guarantee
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
    bearer_a: String,
    bearer_b: String,
}

async fn boot() -> (Harness, nagent_db::Db, Uuid, Uuid) {
    let store = temp_store("audit_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-audit@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-audit@example.com", "B", "local", Some(b"hash"))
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
            "sqlite://file:audit_e2e_app_{}?mode=memory&cache=shared",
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
    let app = nagent_server::audit::routes::build_audit_router()
        .layer(auth_layer)
        .with_state(state);

    (
        Harness {
            app,
            bearer_a,
            bearer_b,
        },
        store,
        user_a,
        user_b,
    )
}

async fn call(h: &Harness, uri: &str, bearer: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut builder = HttpRequest::builder().method("GET").uri(uri);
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

/// Re-emit through `to_rfc3339()` so the inserted TEXT matches the
/// format the repository's `since` filter produces.
fn ts(s: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(s)
        .unwrap()
        .with_timezone(&chrono::Utc)
        .to_rfc3339()
}

async fn insert_auth_event(
    store: &nagent_db::Db,
    user: Uuid,
    kind: &str,
    target_service: Option<&str>,
    occurred_at: &str,
) {
    let id = Uuid::new_v4().to_string();
    let occurred = ts(occurred_at);
    match target_service {
        Some(service) => {
            store
                .raw_insert_one_str(
                    "INSERT INTO auth_events (id, user_id, kind, provider, target_service, occurred_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    &[&id, &user.to_string(), kind, "local", service, &occurred],
                )
                .await
                .expect("insert auth event");
        }
        None => {
            store
                .raw_insert_one_str(
                    "INSERT INTO auth_events (id, user_id, kind, provider, occurred_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    &[&id, &user.to_string(), kind, "local", &occurred],
                )
                .await
                .expect("insert auth event");
        }
    }
}

async fn deliver_webhook(store: &nagent_db::Db, delivery_id: &str, user: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    store
        .admin()
        .webhook_events
        .insert_if_absent(nagent_db::NewWebhookEvent {
            id,
            source: "github".into(),
            delivery_id: delivery_id.into(),
            payload_sha256: "abc123".into(),
            event_summary: None,
        })
        .await
        .expect("insert webhook event");
    store
        .admin()
        .webhook_events
        .attach("github", delivery_id, Some("push"), Some("org/repo"), user)
        .await
        .expect("attach webhook event");
    id
}

#[tokio::test]
async fn unauthenticated_is_rejected() {
    let (h, _store, _a, _b) = boot().await;
    for uri in [
        "/api/audit",
        "/api/audit/auth-events",
        "/api/audit/webhook-events",
        "/api/audit/runs",
        "/api/audit/approvals",
    ] {
        let (status, _body) = call(&h, uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "route {uri}");
    }
}

#[tokio::test]
async fn overview_shape_and_grant_count() {
    let (h, store, user_a, _user_b) = boot().await;

    store
        .for_user(user_a)
        .tool_permissions()
        .grant("web_fetch")
        .await
        .unwrap();
    insert_auth_event(
        &store,
        user_a,
        "login_success",
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;

    let (status, body) = call(&h, "/api/audit", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tool_permissions_count"], 1);
    assert!(body["auth_events"].is_array());
    assert!(body["webhook_events"].is_array());
    assert_eq!(body["auth_events"].as_array().unwrap().len(), 1);
    assert_eq!(body["auth_events"][0]["kind"], "login_success");
    assert!(body["auth_events"][0]["occurred_at"].as_str().is_some());

    // The overview is per-user: user B sees neither the grant nor
    // user A's events.
    let (status, body) = call(&h, "/api/audit", Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tool_permissions_count"], 0);
    assert_eq!(body["auth_events"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn auth_events_scoping_and_filters() {
    let (h, store, user_a, user_b) = boot().await;

    insert_auth_event(
        &store,
        user_a,
        "login_success",
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;
    insert_auth_event(
        &store,
        user_a,
        "credential_access",
        Some("caldav"),
        "2026-06-01T00:00:00Z",
    )
    .await;
    insert_auth_event(&store, user_a, "logout", None, "2026-12-01T00:00:00Z").await;
    insert_auth_event(
        &store,
        user_b,
        "login_success",
        None,
        "2026-07-01T00:00:00Z",
    )
    .await;

    // User A sees their own three rows, newest first.
    let (status, body) = call(&h, "/api/audit/auth-events?limit=50", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 3);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows[0]["kind"], "logout");
    assert_eq!(rows[1]["kind"], "credential_access");
    assert_eq!(rows[1]["target_service"], "caldav");
    assert_eq!(rows[2]["kind"], "login_success");
    // Credential-free contract: the row carries exactly the audit
    // fields and nothing else (AGENTS.md §6).
    let mut keys: Vec<&str> = rows[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "id",
            "ip",
            "kind",
            "occurred_at",
            "provider",
            "target_service",
            "user_agent"
        ]
    );

    // Exact kind filter.
    let (status, body) = call(
        &h,
        "/api/audit/auth-events?kind=credential_access",
        Some(&h.bearer_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["kind"], "credential_access");

    // `since` filter drops the January row.
    let (status, body) = call(
        &h,
        "/api/audit/auth-events?since=2026-05-01T00:00:00Z",
        Some(&h.bearer_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);

    // An unparseable `since` is a 400, not a silent drop.
    let (status, _body) = call(
        &h,
        "/api/audit/auth-events?since=not-a-timestamp",
        Some(&h.bearer_a),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Cross-user: B sees only their own row.
    let (status, body) = call(&h, "/api/audit/auth-events", Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["kind"], "login_success");
}

#[tokio::test]
async fn webhook_events_scoping_and_status_filter() {
    let (h, store, user_a, user_b) = boot().await;

    deliver_webhook(&store, "d1", user_a).await;
    let d2 = deliver_webhook(&store, "d2", user_a).await;
    deliver_webhook(&store, "d3", user_b).await;
    store
        .admin()
        .webhook_events
        .mark_failed(d2, "stale event")
        .await
        .unwrap();

    let (status, body) = call(&h, "/api/audit/webhook-events", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);
    let rows = body["data"].as_array().unwrap();
    assert!(rows.iter().all(|r| r["source"] == "github"));
    assert!(
        rows.iter()
            .any(|r| r["delivery_id"] == "d1" && r["status"] == "pending")
    );
    assert!(rows.iter().any(|r| r["delivery_id"] == "d2"
        && r["status"] == "failed"
        && r["error"] == "stale event"));

    let (status, body) = call(
        &h,
        "/api/audit/webhook-events?status=failed",
        Some(&h.bearer_a),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["delivery_id"], "d2");

    let (status, body) = call(&h, "/api/audit/webhook-events", Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["delivery_id"], "d3");
}

#[tokio::test]
async fn runs_and_approvals_endpoints() {
    let (h, store, user_a, _user_b) = boot().await;

    let blueprint = store
        .for_user(user_a)
        .blueprints()
        .create(nagent_db::NewBlueprint {
            name: "audit-bp".into(),
            description: "d".into(),
            graph: "{}".into(),
            skills: None,
        })
        .await
        .expect("create blueprint");
    let run = store
        .for_user(user_a)
        .blueprints()
        .start_run(nagent_db::NewBlueprintRun {
            blueprint_id: blueprint.id,
            inputs: "{}".into(),
            source: "manual".into(),
            schedule_id: None,
            webhook_event_id: None,
            sandbox_id: None,
        })
        .await
        .expect("start run");
    store
        .for_user(user_a)
        .blueprints()
        .finish_run(run.id, "ok", None, None)
        .await
        .expect("finish run");
    store
        .for_user(user_a)
        .pending_approvals()
        .create(nagent_db::NewPendingApproval {
            run_id: run.id,
            tool_name: "email_send".into(),
            args_summary: "to=a@b.c".into(),
        })
        .await
        .expect("create approval");

    let (status, body) = call(&h, "/api/audit/runs", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["blueprint"], "audit-bp");
    assert_eq!(body["data"][0]["status"], "ok");
    assert_eq!(body["data"][0]["source"], "manual");
    assert!(body["data"][0]["started_at"].as_str().is_some());
    assert!(body["data"][0]["finished_at"].as_str().is_some());

    let (status, body) = call(&h, "/api/audit/runs?status=failed", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, body) = call(&h, "/api/audit/approvals", Some(&h.bearer_a)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["tool_name"], "email_send");
    assert_eq!(body["data"][0]["status"], "pending");
    // The audit center surfaces decisions, not call payloads:
    // `args_summary` never leaves the store.
    assert!(body["data"][0].get("args_summary").is_none());

    let (status, body) = call(&h, "/api/audit/runs", Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, body) = call(&h, "/api/audit/approvals", Some(&h.bearer_b)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

async fn raw_get(h: &Harness, uri: &str, bearer: &str) -> (StatusCode, String, String) {
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("GET")
                .uri(uri)
                .header(axum::http::header::AUTHORIZATION, bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, ctype, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn audit_export_csv_auth_events() {
    let (h, store, user_a, _user_b) = boot().await;
    insert_auth_event(
        &store,
        user_a,
        "login_success",
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;
    insert_auth_event(
        &store,
        user_a,
        "credential_access",
        Some("caldav"),
        "2026-06-01T00:00:00Z",
    )
    .await;

    let (status, ctype, body) = raw_get(
        &h,
        "/api/audit/export?format=csv&source=auth-events",
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(ctype.starts_with("text/csv"), "got content-type: {ctype}");
    assert!(
        body.starts_with("kind,provider,target_service,occurred_at\n"),
        "csv header row missing: {body}"
    );
    assert!(body.contains("login_success,local,,"));
    assert!(body.contains("credential_access,local,caldav,"));
}

#[tokio::test]
async fn audit_export_json_auth_events() {
    let (h, store, user_a, _user_b) = boot().await;
    insert_auth_event(
        &store,
        user_a,
        "login_success",
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;

    let (status, _ctype, body) = raw_get(
        &h,
        "/api/audit/export?format=json&source=auth-events",
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let data = parsed["data"].as_array().unwrap();
    assert_eq!(data.len(), 1);
    // Whitelisted fields only (AGENTS.md §6): no ip, no user_agent.
    let mut keys: Vec<String> = data[0].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec!["kind", "occurred_at", "provider", "target_service"]
    );
}

#[tokio::test]
async fn audit_export_rejects_bad_format() {
    let (h, _store, _a, _b) = boot().await;
    let (status, _, _) = raw_get(
        &h,
        "/api/audit/export?format=xml&source=auth-events",
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn audit_export_rejects_bad_source() {
    let (h, _store, _a, _b) = boot().await;
    let (status, _, _) = raw_get(&h, "/api/audit/export?source=nonexistent", &h.bearer_a).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn audit_export_is_user_scoped() {
    let (h, store, user_a, _user_b) = boot().await;
    insert_auth_event(
        &store,
        user_a,
        "login_success",
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;

    let (status, _, body) = raw_get(&h, "/api/audit/export?format=json", &h.bearer_b).await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(parsed["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn audit_export_csv_escapes_commas_and_quotes() {
    let (h, store, user_a, _user_b) = boot().await;
    insert_auth_event(&store, user_a, "weird,\"kind", None, "2026-01-01T00:00:00Z").await;

    let (status, _, body) = raw_get(
        &h,
        "/api/audit/export?format=csv&source=auth-events",
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("\"weird,\"\"kind\",local,,"),
        "RFC 4180 escaping missing: {body}"
    );
}

#[tokio::test]
async fn audit_export_honours_from_to_window() {
    let (h, store, user_a, _user_b) = boot().await;
    insert_auth_event(&store, user_a, "old", None, "2026-01-01T00:00:00Z").await;
    insert_auth_event(&store, user_a, "mid", None, "2026-06-01T00:00:00Z").await;
    insert_auth_event(&store, user_a, "new", None, "2026-12-01T00:00:00Z").await;

    let (status, _, body) = raw_get(
        &h,
        "/api/audit/export?format=json&from=2026-03-01T00:00:00Z&to=2026-09-01T00:00:00Z",
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let data = parsed["data"].as_array().unwrap();
    assert_eq!(data.len(), 1, "{body}");
    assert_eq!(data[0]["kind"], "mid");
}
