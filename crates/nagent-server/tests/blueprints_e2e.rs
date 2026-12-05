//! End-to-end tests for the blueprints + tasks HTTP surface (plan
//! 1796228370881): `GET/POST /api/blueprints`,
//! `GET/PUT/DELETE /api/blueprints/:name`, `…/duplicate`,
//! `…/meta/node-types`, `POST …/run` (SSE), `…/runs*`, and
//! `/api/tasks*` — auth gating, CRUD, duplicate-name 409, graph
//! validation 400, cross-user isolation, and a full run of a
//! text → output pipeline (plus a failing LLM node run).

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
        .create(&format!("{tag}@example.com"), "Bp", "local", Some(b"hash"))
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
    assert!(
        state.blueprints.is_some(),
        "blueprints state must be wired when auth + key are present"
    );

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

/// SSE-aware variant of `call`: returns (status, raw text body).
async fn call_raw(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: Option<&str>,
) -> (StatusCode, String) {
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
    (status, String::from_utf8_lossy(&bytes).into_owned())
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

fn llm_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "hello" } },
            { "id": "l1", "type": "llm.prompt", "name": "llm", "position": {"x":300,"y":0},
              "config": { "model": "internal/llama3.1", "template": "Say hi to {{input}}" } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":600,"y":0},
              "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "l1", "to_port": "input" },
            { "id": "e2", "from": "l1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

fn bp_body(name: &str, graph: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "name": name, "description": format!("desc {name}"), "graph": graph })
}

#[tokio::test]
async fn blueprints_crud_conflict_and_validation() {
    let (h, _store, _user) = boot("bp_crud").await;

    let (status, _) = call(&h, "GET", "/api/blueprints", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(&h, "GET", "/api/blueprints", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pr-review", text_graph("review this"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "pr-review");
    assert_eq!(body["graph"]["nodes"].as_array().unwrap().len(), 2);

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pr-review", text_graph("dup"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "duplicate name → 409: {body}");

    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("Bad Name", text_graph("x"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Cycle → 400 with the validator message.
    let cyclic = serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "a", "type": "llm.prompt", "config": {"model":"m","template":"{{input}}"} },
            { "id": "b", "type": "llm.prompt", "config": {"model":"m","template":"{{input}}"} }
        ],
        "edges": [
            { "id": "e1", "from": "a", "from_port": "out", "to": "b", "to_port": "input" },
            { "id": "e2", "from": "b", "from_port": "out", "to": "a", "to_port": "input" }
        ]
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("cyclic", cyclic)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.to_string().contains("cycle"),
        "expected cycle error: {body}"
    );

    // Unknown node type → 400.
    let unknown = serde_json::json!({
        "version": 1,
        "nodes": [ { "id": "x", "type": "input.nope", "config": {} } ],
        "edges": []
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("unknown", unknown)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("unknown node type"), "{body}");

    // GET one + PUT rename + DELETE.
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/pr-review",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "pr-review");

    let (status, body) = call(
        &h,
        "PUT",
        "/api/blueprints/pr-review",
        Some(bp_body("pr-audit", text_graph("audit this"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "pr-audit");

    let (status, _) = call(
        &h,
        "DELETE",
        "/api/blueprints/pr-audit",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&h, "GET", "/api/blueprints/pr-audit", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn node_types_meta_lists_five_v1_types() {
    let (h, _store, _user) = boot("bp_meta").await;
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/meta/node-types",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let types: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "input.github_pr",
            "input.shortcut_story",
            "input.text",
            "llm.prompt",
            "output.text"
        ]
    );
}

#[tokio::test]
async fn tasks_crud_references_blueprint() {
    let (h, _store, _user) = boot("bp_tasks").await;

    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pipe", text_graph("do it"))),
        Some(&h.bearer),
    )
    .await;

    // Task pointing at a missing blueprint → 404.
    let (status, _) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({ "name": "review", "blueprint": "ghost" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({ "name": "review", "blueprint": "pipe" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "review");
    assert_eq!(body["blueprint"], "pipe");

    let (status, _) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({ "name": "review", "blueprint": "pipe" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = call(&h, "GET", "/api/tasks", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);

    let (status, body) = call(
        &h,
        "GET",
        "/api/tasks/review/blueprint",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "pipe");

    let (status, _) = call(&h, "DELETE", "/api/tasks/review", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn cross_user_isolation_is_404() {
    let (h, store, _user) = boot("bp_iso").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("mine", text_graph("x"))),
        Some(&h.bearer),
    )
    .await;

    let other = store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"h"))
        .await
        .unwrap();
    let session = store
        .admin()
        .sessions
        .create(other, Duration::from_secs(3600), None, None)
        .await
        .unwrap();
    let other_bearer = format!("Bearer {}", session.plaintext_token.unwrap());

    let (status, _) = call(&h, "GET", "/api/blueprints/mine", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/blueprints/mine",
        None,
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(&h, "GET", "/api/blueprints", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
}

#[tokio::test]
async fn run_text_pipeline_streams_sse_and_persists() {
    let (h, _store, _user) = boot("bp_run").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pipe", text_graph("default text"))),
        Some(&h.bearer),
    )
    .await;

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/pipe/run",
        Some(serde_json::json!({ "inputs": { "t1": "overridden!" } })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: node_started"), "{raw}");
    assert!(raw.contains("event: node_output"), "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
    assert!(
        raw.contains("overridden!"),
        "run input override must win: {raw}"
    );
    assert!(raw.contains("[DONE]"), "{raw}");

    // The run is persisted as ok with the output text.
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/pipe/runs",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    let run_id = body["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(body["data"][0]["status"], "ok");

    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/blueprints/pipe/runs/{run_id}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["outputs"]["o1"]["text"], "overridden!");

    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/blueprints/pipe/runs/{run_id}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn run_with_failing_llm_node_persists_failed() {
    let (h, _store, _user) = boot("bp_runfail").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("llmpipe", llm_graph())),
        Some(&h.bearer),
    )
    .await;

    // The test app has no reachable LLM upstream; the llm node must
    // fail and the run must be persisted as failed (never panic).
    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/llmpipe/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: node_error"), "{raw}");
    assert!(raw.contains("event: run_failed"), "{raw}");

    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/llmpipe/runs",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"][0]["status"], "failed");
    assert!(body["data"][0]["error"].is_string());
}

#[tokio::test]
async fn delete_then_recreate_same_name_succeeds() {
    let (h, _store, _user) = boot("bp_recreate").await;
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("recreate-me", text_graph("one"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // A task and a run reference the blueprint; both cascade on delete.
    let (status, _) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({ "name": "recreate-task", "blueprint": "recreate-me" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/blueprints/recreate-me",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &h,
        "GET",
        "/api/blueprints/recreate-me",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("recreate-me", text_graph("two"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "recreate after delete must not 409: {body}"
    );
    assert_eq!(body["name"], "recreate-me");
}

fn two_input_graph(second_text: &str) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "main", "position": {"x":0,"y":0},
              "config": { "text": "default main" } },
            { "id": "t2", "type": "input.text", "name": "extra", "position": {"x":0,"y":120},
              "config": { "text": second_text } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":300,"y":0},
              "config": { "format": "markdown" } }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

#[tokio::test]
async fn task_params_lifecycle_save_missing_prune_and_run() {
    let (h, _store, _user) = boot("bp_taskparams").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pipe", text_graph("default main"))),
        Some(&h.bearer),
    )
    .await;

    // Save with params: unknown node ids are pruned server-side.
    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({
            "name": "review",
            "blueprint": "pipe",
            "params": { "t1": { "text": "stored value" }, "ghost": { "text": "x" } }
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["params"]["t1"]["text"], "stored value");
    assert!(body["params"].get("ghost").is_none());
    assert_eq!(body["missing_inputs"].as_array().unwrap().len(), 0);

    // A task saved without params is flagged missing its input.
    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({ "name": "bare", "blueprint": "pipe" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["missing_inputs"][0], "t1");

    // Adding an input node to the blueprint flags existing tasks.
    let (status, _) = call(
        &h,
        "PUT",
        "/api/blueprints/pipe",
        Some(bp_body("pipe", two_input_graph("extra default"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&h, "GET", "/api/tasks", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let review = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "review")
        .unwrap()
        .clone();
    assert_eq!(review["missing_inputs"][0], "t2");
    assert_eq!(review["params"]["t1"]["text"], "stored value");

    // Saving the task with the new input clears the flag.
    let (status, body) = call(
        &h,
        "PUT",
        "/api/tasks/review",
        Some(serde_json::json!({
            "name": "review",
            "blueprint": "pipe",
            "params": { "t1": { "text": "stored value" }, "t2": { "text": "extra stored" } }
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["missing_inputs"].as_array().unwrap().len(), 0);

    // Removing the input node from the blueprint prunes its stored params
    // from every task of that blueprint.
    let (status, _) = call(
        &h,
        "PUT",
        "/api/blueprints/pipe",
        Some(bp_body("pipe", text_graph("default main"))),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&h, "GET", "/api/tasks", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    let review = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "review")
        .unwrap()
        .clone();
    assert_eq!(review["params"]["t1"]["text"], "stored value");
    assert!(review["params"].get("t2").is_none());
    assert_eq!(review["missing_inputs"].as_array().unwrap().len(), 0);

    // Running the task uses the stored params as input overrides.
    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/tasks/review/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
    assert!(raw.contains("stored value"), "stored param must win: {raw}");

    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/pipe/runs",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["data"][0]["inputs"]["t1"], "stored value");
    assert_eq!(body["data"][0]["status"], "ok");

    // Unknown task → 404.
    let (status, _) = call_raw(
        &h,
        "POST",
        "/api/tasks/ghost/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recent_runs_endpoint_lists_runs_across_blueprints_with_names() {
    let (h, store, _user) = boot("bp_recentruns").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("pipe", text_graph("default main"))),
        Some(&h.bearer),
    )
    .await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("solo", text_graph("lone default"))),
        Some(&h.bearer),
    )
    .await;
    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({
            "name": "review",
            "blueprint": "pipe",
            "params": { "t1": { "text": "stored value" } }
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // One run through the task (bound to "pipe"), one direct blueprint
    // run (no task bound to "solo").
    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/tasks/review/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/solo/run",
        Some(serde_json::json!({ "inputs": { "t1": "direct" } })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");

    // The aggregated endpoint must not be swallowed by /api/tasks/:name.
    let (status, body) = call(&h, "GET", "/api/tasks/runs", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2, "{body}");
    let runs = body["data"].as_array().unwrap();
    let pipe_run = runs
        .iter()
        .find(|r| r["blueprint"] == "pipe")
        .expect("pipe run listed");
    assert_eq!(pipe_run["task"], "review");
    assert_eq!(pipe_run["status"], "ok");
    assert!(pipe_run["id"].as_str().is_some());
    assert!(pipe_run["started_at"].as_str().is_some());
    let solo_run = runs
        .iter()
        .find(|r| r["blueprint"] == "solo")
        .expect("solo run listed");
    assert!(solo_run["task"].is_null());

    let (status, body) = call(&h, "GET", "/api/tasks/runs?limit=1", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");

    // Another user of the same store sees none of these runs.
    let other_id = store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"hash"))
        .await
        .expect("create other user");
    let other_session = store
        .admin()
        .sessions
        .create(other_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create other session");
    let other_bearer = format!(
        "Bearer {}",
        other_session.plaintext_token.clone().expect("token")
    );
    let (status, body) = call(&h, "GET", "/api/tasks/runs", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 0, "{body}");

    // Unauthenticated → 401.
    let (status, _) = call(&h, "GET", "/api/tasks/runs", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
