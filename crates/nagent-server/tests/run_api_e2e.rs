//! End-to-end tests for the async headless run API (plan
//! 1797854400000, H6): `async_mode` / `?async=1` on the run POSTs
//! (202 + JSON handle), the persisted event log polled via
//! `GET /api/runs/{id}/events`, artifacts, the approvals alias routes,
//! cross-user 404, and the delete cascade. The SSE default path is
//! asserted byte-compatible (event names + `[DONE]`).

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

async fn boot(tag: &str) -> (Harness, nagent_db::Db, Uuid) {
    let store = temp_store(tag).await;
    let user_id = store
        .admin()
        .users
        .create(&format!("{tag}@example.com"), "Run", "local", Some(b"hash"))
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
            "sqlite://file:{tag}_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    let key = Arc::new(
        nagent_server::credentials::CredentialsKey::from_hex(
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        )
        .expect("key"),
    );
    let resolver = Arc::new(nagent_server::credentials::CredentialResolver::new(
        store.clone(),
        key.clone(),
        None,
        None,
    ));
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(resolver, key)
        .build();
    assert!(state.blueprints.is_some());

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::blueprints::routes::build_blueprints_router(state.clone())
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

async fn call_raw(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: Option<&str>,
) -> (StatusCode, String, Option<String>) {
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
    let content_type = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        content_type,
    )
}

fn text_graph(text: &str) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": text } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":300,"y":0},
              "config": { "format": "markdown" } }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

async fn create_pipe(h: &Harness, name: &str) {
    let (status, body) = call(
        h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": name,
            "description": "pipe",
            "graph": text_graph("default text"),
        })),
        Some(&h.bearer),
    )
    .await;
    assert!(
        status == StatusCode::OK || status == StatusCode::CREATED,
        "{status} {body}"
    );
}

async fn wait_run_finished(h: &Harness, run_id: &str) -> serde_json::Value {
    for _ in 0..100 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/runs/{run_id}"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let s = body["data"]["status"].as_str().unwrap_or("");
        if s == "ok" || s == "failed" {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run never finished");
}

#[tokio::test]
async fn async_run_returns_202_and_events_poll_to_run_finished() {
    let (h, _store, _user) = boot("run_async").await;
    create_pipe(&h, "pipe").await;

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/pipe/run",
        Some(serde_json::json!({ "inputs": { "t1": "async hello" }, "async_mode": true })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = body["run_id"].as_str().expect("run_id").to_string();
    assert_eq!(body["status"], "running");
    assert_eq!(body["events_url"], format!("/api/runs/{run_id}/events"));

    // Poll the event log until run_finished shows up.
    let mut seen_finished = false;
    let mut last_seq = -1i64;
    for _ in 0..100 {
        let (status, body) = call(
            &h,
            "GET",
            &format!("/api/runs/{run_id}/events?after={last_seq}"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rows = body["data"].as_array().cloned().unwrap_or_default();
        for row in &rows {
            let seq = row["seq"].as_i64().unwrap();
            assert!(seq > last_seq, "seq must be monotonic");
            last_seq = seq;
            let ev = &row["event"];
            if ev["event"] == "run_finished" {
                seen_finished = true;
            }
        }
        if seen_finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(seen_finished, "run_finished event never persisted");

    let body = wait_run_finished(&h, &run_id).await;
    assert_eq!(body["data"]["status"], "ok");
    let events_count = body["data"]["events_count"].as_i64().unwrap_or(-1);
    assert!(
        events_count >= 3,
        "expected run_started + node events, got {events_count}"
    );
    assert_eq!(body["data"]["pending_approvals"], 0);
    let artifacts = body["data"]["artifacts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        artifacts.iter().any(|a| a["name"] == "result.json"),
        "result.json artifact expected: {artifacts:?}"
    );

    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/runs/{run_id}/artifacts"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "result.json")
    );

    let (status, text, content_type) = call_raw(
        &h,
        "GET",
        &format!("/api/runs/{run_id}/artifacts/result.json"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("application/json"));
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("artifact is JSON");
    assert_eq!(parsed["outputs"]["o1"]["text"], "async hello");

    // after=<last seq> returns nothing new; limit=1 caps the page.
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/runs/{run_id}/events?after={last_seq}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/runs/{run_id}/events?limit=1"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
}

#[tokio::test]
async fn async_query_alias_and_sse_default_unchanged() {
    let (h, _store, _user) = boot("run_alias").await;
    create_pipe(&h, "pipe").await;

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/pipe/run?async=1",
        Some(serde_json::json!({ "inputs": {} })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert!(body["run_id"].as_str().is_some());

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks/pipe/run?async=true",
        None,
        Some(&h.bearer),
    )
    .await;
    // No task named `pipe` exists → 404, but the alias must parse
    // (a malformed query would 400/500, not 404).
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Default path stays SSE with the same frame names.
    let (status, raw, content_type) = call_raw(
        &h,
        "POST",
        "/api/blueprints/pipe/run",
        Some(serde_json::json!({ "inputs": { "t1": "sse hello" } })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("text/event-stream"));
    assert!(raw.contains("event: run_started"), "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
    assert!(raw.contains("sse hello"), "{raw}");
    assert!(raw.contains("[DONE]"), "{raw}");
}

#[tokio::test]
async fn cross_user_run_api_is_404_and_delete_cascades_events() {
    let (h, store, _user) = boot("run_iso").await;
    create_pipe(&h, "pipe").await;

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/pipe/run",
        Some(serde_json::json!({ "inputs": {}, "async_mode": true })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = body["run_id"].as_str().unwrap().to_string();
    let _ = wait_run_finished(&h, &run_id).await;

    // Second user on the same store: every /api/runs route must 404.
    let user2 = store
        .admin()
        .users
        .create("run_iso2@example.com", "Two", "local", Some(b"hash"))
        .await
        .expect("create user2");
    let session2 = store
        .admin()
        .sessions
        .create(user2, Duration::from_secs(3600), None, None)
        .await
        .expect("create session2");
    let bearer2 = format!(
        "Bearer {}",
        session2.plaintext_token.clone().expect("token2")
    );
    for uri in [
        format!("/api/runs/{run_id}"),
        format!("/api/runs/{run_id}/events"),
        format!("/api/runs/{run_id}/artifacts"),
        format!("/api/runs/{run_id}/artifacts/result.json"),
        format!("/api/runs/{run_id}/approvals"),
    ] {
        let (status, _) = call(&h, "GET", &uri, None, Some(&bearer2)).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{uri} must be invisible cross-user"
        );
    }
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/runs/{run_id}/approvals/{}", Uuid::new_v4()),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&bearer2),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Unknown approval id for the owning user → 404 as well.
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/runs/{run_id}/approvals/{}", Uuid::new_v4()),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Delete the run through the per-blueprint route: the global
    // routes must 404 afterwards (event/artifact rows cascaded).
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/blueprints/pipe/runs/{run_id}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/runs/{run_id}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/runs/{run_id}/events"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
