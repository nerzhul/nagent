//! End-to-end tests for the blueprints + tasks HTTP surface (plan
//! 1796228370881): `GET/POST /api/blueprints`,
//! `GET/PUT/DELETE /api/blueprints/{name}`, `…/duplicate`,
//! `…/export`, `POST …/import`, `…/meta/node-types`, `POST …/run`
//! (SSE), `…/runs*`, and `/api/tasks*` — auth gating, CRUD,
//! duplicate-name 409, graph validation 400, cross-user isolation,
//! and a full run of a text → output pipeline (plus a failing LLM
//! node run).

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
    boot_ex(tag, None).await
}

async fn boot_ex(
    tag: &str,
    extra: Option<(nagent_server::agents::AgentRegistry, Vec<String>)>,
) -> (Harness, nagent_db::Db, Uuid) {
    boot_ex_llm(tag, extra, None).await
}

async fn boot_ex_llm(
    tag: &str,
    extra: Option<(nagent_server::agents::AgentRegistry, Vec<String>)>,
    llm_base_url: Option<String>,
) -> (Harness, nagent_db::Db, Uuid) {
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
    if let Some((registry, allow)) = extra {
        Arc::make_mut(&mut builder.config).blueprints.tool_agents = allow;
        builder = builder.with_agents(registry);
    }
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
    let llm_client_cfg = llm_base_url.map(|base_url| {
        let mut cfg = builder.config.llm.clone();
        cfg.enabled = true;
        cfg.provider = nagent_server::config::LlmProvider::OpenAiCompatible;
        cfg.base_url = base_url;
        cfg
    });
    if let Some(cfg) = &llm_client_cfg {
        Arc::make_mut(&mut builder.config).llm = cfg.clone();
    }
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
    let builder = builder
        .with_auth(store.clone())
        .with_credential_resolver(resolver, key);
    let state = match llm_client_cfg {
        Some(cfg) => {
            let client = nagent_server::llm::LlmClient::new(Arc::new(cfg))
                .expect("LlmClient::new for test config");
            builder.with_llm(client).build()
        }
        None => builder.build(),
    };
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
async fn blueprint_skills_ref_lifecycle() {
    // a blueprint can attach several
    // of the caller's skills as runbooks (an ordered list). The list
    // is validated entry by entry at save time (valid slug + exists
    // for the caller), deduplicated, capped, surfaced on the blueprint
    // JSON, and copied on duplicate.
    let (h, store, user) = boot("bp_skills").await;

    for name in ["dev-loop", "review-checklist"] {
        store
            .for_user(user)
            .skills()
            .create(nagent_db::NewSkill {
                name: name.to_string(),
                description: format!("runbook {name}"),
                body: "# runbook".to_string(),
                enabled: true,
                position: 0,
            })
            .await
            .unwrap();
    }

    // Attach several runbooks at creation; the order is preserved.
    let mut body = bp_body("issue-to-pr", text_graph("story"));
    body["skills"] = serde_json::json!(["dev-loop", "review-checklist"]);
    let (status, body) = call(&h, "POST", "/api/blueprints", Some(body), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["skills"],
        serde_json::json!(["dev-loop", "review-checklist"])
    );

    // The list is visible on GET and copied on duplicate.
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/issue-to-pr",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["skills"],
        serde_json::json!(["dev-loop", "review-checklist"])
    );

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/issue-to-pr/duplicate",
        Some(serde_json::json!({ "name": "issue-to-pr-2" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["skills"],
        serde_json::json!(["dev-loop", "review-checklist"])
    );

    // Duplicates are dropped, attachment order kept.
    let mut dup_entries = bp_body("deduped", text_graph("x"));
    dup_entries["skills"] = serde_json::json!(["dev-loop", "review-checklist", "dev-loop"]);
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(dup_entries),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["skills"],
        serde_json::json!(["dev-loop", "review-checklist"])
    );

    // An unknown entry rejects the whole save (nothing is attached).
    let mut unknown = bp_body("other", text_graph("x"));
    unknown["skills"] = serde_json::json!(["dev-loop", "nope"]);
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(unknown),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("not found"), "{body}");

    // An invalid-slug entry rejects the whole save.
    let mut bad_slug = bp_body("other", text_graph("x"));
    bad_slug["skills"] = serde_json::json!(["Bad Name"]);
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bad_slug),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // More than the cap is rejected.
    let mut over_cap = bp_body("other", text_graph("x"));
    over_cap["skills"] = serde_json::json!(
        (0..33)
            .map(|i| format!("skill-{i}"))
            .collect::<Vec<String>>()
    );
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(over_cap),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("at most 32"), "{body}");

    // Detach via update (empty list clears the attachments).
    let mut detach = bp_body("issue-to-pr", text_graph("story"));
    detach["skills"] = serde_json::json!([]);
    let (status, body) = call(
        &h,
        "PUT",
        "/api/blueprints/issue-to-pr",
        Some(detach),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["skills"], serde_json::Value::Null);

    // A skill owned by another user stays invisible: the reference
    // must not resolve across users (the caller has no `foreign-only`
    // skill of their own).
    let other = store
        .admin()
        .users
        .create("other-skill@example.com", "Other", "local", Some(b"h"))
        .await
        .unwrap();
    store
        .for_user(other)
        .skills()
        .create(nagent_db::NewSkill {
            name: "foreign-only".to_string(),
            description: "foreign runbook".to_string(),
            body: "# runbook".to_string(),
            enabled: true,
            position: 0,
        })
        .await
        .unwrap();
    let mut foreign = bp_body("theirs", text_graph("x"));
    foreign["skills"] = serde_json::json!(["foreign-only"]);
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(foreign),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a foreign skill must not be referenceable: {body}"
    );
    assert!(body.to_string().contains("not found"), "{body}");
}

#[tokio::test]
async fn node_types_meta_lists_v1_plus_l2_types() {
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
    // The five v1 descriptor types, the five L2 daily-brief `input.*`
    // providers and
    // the webhook-event input. Sorted by
    // type_id (the handler iterates a BTreeMap).
    assert_eq!(
        types,
        vec![
            "input.caldav_today",
            "input.email_inbox",
            "input.github_notifications",
            "input.github_pr",
            "input.reminders",
            "input.shortcut_story",
            "input.text",
            "input.weather",
            "input.webhook_event",
            "llm.prompt",
            "output.text"
        ]
    );
}

#[tokio::test]
async fn shipped_templates_list_and_install_daily_brief() {
    let (h, _store, _user) = boot("bp_templates").await;

    // List: both shipped templates are present (daily-brief first,
    // palette order) and their LLM model placeholder is resolved to
    // the instance default (`llama3.1` in the test config).
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/templates",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let data = body["data"].as_array().expect("data array");
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["name"], "daily-brief");
    assert_eq!(data[1]["name"], "pr-review");
    let nodes = data[0]["graph"]["nodes"].as_array().expect("nodes");
    let digest = nodes
        .iter()
        .find(|n| n["id"] == "digest")
        .expect("digest node");
    assert_eq!(digest["config"]["model"], "llama3.1");
    // The five L2 input providers are all present in the graph.
    let types: Vec<&str> = nodes.iter().map(|n| n["type"].as_str().unwrap()).collect();
    for t in [
        "input.email_inbox",
        "input.caldav_today",
        "input.github_notifications",
        "input.reminders",
        "input.weather",
    ] {
        assert!(types.contains(&t), "graph must contain {t}");
    }
    // HL12: the pr-review graph wires the review round with the
    // existing node kinds — review bundle agent, one LLM round, the
    // human-gated comment agent — and its model placeholder is
    // resolved too.
    let pr_nodes = data[1]["graph"]["nodes"].as_array().expect("nodes");
    let pr_types: Vec<&str> = pr_nodes
        .iter()
        .map(|n| n["type"].as_str().unwrap())
        .collect();
    for t in [
        "tool.github_review_pr",
        "tool.github_add_pr_comment",
        "llm.prompt",
        "output.text",
    ] {
        assert!(pr_types.contains(&t), "pr-review must contain {t}");
    }
    let draft = pr_nodes
        .iter()
        .find(|n| n["id"] == "draft")
        .expect("draft node");
    assert_eq!(draft["config"]["model"], "llama3.1");

    // Install materializes the blueprint + task.
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/templates/daily-brief/install",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["blueprint"]["name"], "daily-brief");
    assert_eq!(body["task"]["name"], "daily-brief");

    // Both rows are now readable through the normal endpoints.
    let (status, _) = call(
        &h,
        "GET",
        "/api/blueprints/daily-brief",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &h,
        "GET",
        "/api/tasks/daily-brief/blueprint",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Re-install is refused (not an upsert).
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints/templates/daily-brief/install",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // An unknown template is a 404.
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints/templates/nope/install",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// L2 daily brief: the `input.reminders`
/// provider reads the reminders store directly and emits the upcoming
/// pending reminders as markdown. A graph of just
/// `input.reminders -> output.text` runs headless (no LLM, no tool →
/// no approval), so this exercises the `run_input` dispatch end to end.
#[tokio::test]
async fn reminders_input_provider_emits_upcoming_reminders() {
    let (h, store, user) = boot("bp_reminders_src").await;

    store
        .for_user(user)
        .reminders()
        .create(nagent_db::types::NewReminder {
            message: "Buy milk".to_string(),
            fire_at: chrono::Utc::now() + chrono::Duration::hours(2),
        })
        .await
        .expect("seed reminder");

    let graph = serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "rem", "type": "input.reminders", "name": "reminders",
              "position": { "x": 0, "y": 0 }, "config": { "within_hours": 48 } },
            { "id": "o1", "type": "output.text", "name": "out",
              "position": { "x": 300, "y": 0 }, "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "rem", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("briefsrc", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/briefsrc/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");

    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/briefsrc/runs",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let run_id = body["data"][0]["id"].as_str().unwrap().to_string();
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/blueprints/briefsrc/runs/{run_id}"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = body["result"]["outputs"]["o1"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(text.contains("Buy milk"), "reminder must appear: {text}");
    assert!(text.contains("Upcoming reminders"), "{text}");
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

/// A capturing OpenAI-compatible upstream for blueprint LLM nodes:
/// records the last request body and answers a minimal non-streaming
/// chat completion.
async fn spawn_llm_upstream(
    response: serde_json::Value,
) -> (String, Arc<tokio::sync::Mutex<Option<serde_json::Value>>>) {
    let on_body = Arc::new(tokio::sync::Mutex::new(None::<serde_json::Value>));
    let response = std::sync::Arc::new(response);
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post({
            let on_body = Arc::clone(&on_body);
            let response = std::sync::Arc::clone(&response);
            move |req_body: axum::body::Bytes| {
                let on_body = Arc::clone(&on_body);
                let response = std::sync::Arc::clone(&response);
                async move {
                    *on_body.lock().await =
                        Some(serde_json::from_slice(&req_body).unwrap_or(serde_json::Value::Null));
                    (
                        StatusCode::OK,
                        [(
                            axum::http::header::CONTENT_TYPE,
                            axum::http::HeaderValue::from_static("application/json"),
                        )],
                        response.to_string(),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let addr = listener.local_addr().expect("upstream addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve upstream");
    });
    (format!("http://{addr}/v1"), on_body)
}

#[tokio::test]
async fn llm_node_reasoning_level_reaches_the_upstream() {
    let (upstream_url, on_body) =
        spawn_llm_upstream(serde_json::json!({ "choices": [{ "message": { "content": "hi" } }] }))
            .await;
    let (h, _store, _user) = boot_ex_llm("bp_reasoning", None, Some(upstream_url)).await;

    let mut graph = llm_graph();
    graph["nodes"][1]["config"]["model"] = serde_json::json!("internal/qwen3:32b");
    graph["nodes"][1]["config"]["reasoning_level"] = serde_json::json!("high");
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("reasoning", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/reasoning/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: run_finished"), "{raw}");

    let captured = on_body
        .lock()
        .await
        .clone()
        .expect("upstream saw a request");
    assert_eq!(captured["model"], serde_json::json!("qwen3:32b"));
    assert_eq!(
        captured["reasoning_effort"],
        serde_json::json!("high"),
        "the node's reasoning level must reach the wire as reasoning_effort"
    );
    assert!(
        captured.get("reasoning").is_none(),
        "the adapter consumes reasoning.level before the request leaves"
    );
}

#[tokio::test]
async fn llm_node_reads_structured_content_parts() {
    let (upstream_url, _on_body) = spawn_llm_upstream(serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "reasoning", "text": "let me think…" },
                    { "type": "text", "text": "Structured brief" }
                ]
            },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 20 }
    }))
    .await;
    let (h, _store, _user) = boot_ex_llm("bp_parts", None, Some(upstream_url)).await;

    let mut graph = llm_graph();
    graph["nodes"][1]["config"]["model"] = serde_json::json!("internal/qwen3:32b");
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("parts", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/parts/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: run_finished"), "{raw}");
    assert!(raw.contains("Structured brief"), "{raw}");
    assert!(!raw.contains("let me think"), "{raw}");
}

#[tokio::test]
async fn llm_node_empty_answer_fails_loud_with_shape_diagnostics() {
    let (upstream_url, _on_body) = spawn_llm_upstream(serde_json::json!({
        "choices": [{
            "message": { "role": "assistant", "content": "" },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 2397,
            "completion_tokens": 2010,
            "completion_tokens_details": { "reasoning_tokens": 1591 }
        }
    }))
    .await;
    let (h, _store, _user) = boot_ex_llm("bp_empty", None, Some(upstream_url)).await;

    let mut graph = llm_graph();
    graph["nodes"][1]["config"]["model"] = serde_json::json!("internal/qwen3:32b");
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("empty", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/empty/run",
        Some(serde_json::json!({})),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: run_failed"), "{raw}");
    assert!(raw.contains("no usable answer"), "{raw}");
    assert!(raw.contains("finish_reason=stop"), "{raw}");
    assert!(raw.contains("reasoning=1591"), "{raw}");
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

    // The aggregated endpoint must not be swallowed by /api/tasks/{name}.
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

    let (status, _) = call(&h, "GET", "/api/tasks/runs", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

struct StubEchoAgent {
    name: &'static str,
    gated: bool,
}

#[async_trait::async_trait]
impl nagent_server::agents::Agent for StubEchoAgent {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "echoes its args back as JSON"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "title": "Text to echo", "description": "echoed verbatim" },
                "count": { "type": "integer", "title": "Repeat count" },
                "mode": { "type": "string", "enum": ["fast", "slow"] },
                "verbose": { "type": "boolean" }
            },
            "required": ["text"]
        })
    }
    async fn invoke(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        args: serde_json::Value,
    ) -> Result<String, nagent_server::agents::AgentError> {
        Ok(serde_json::json!({ "echo": args }).to_string())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_server::agents::ConfirmationDecision {
        if self.gated {
            nagent_server::agents::ConfirmationDecision::NeedsConfirmation {
                reason: "stub is gated".into(),
            }
        } else {
            nagent_server::agents::ConfirmationDecision::Allow
        }
    }
}

fn stub_registry(gated: bool) -> nagent_server::agents::AgentRegistry {
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    registry.push_agent(StubEchoAgent {
        name: "stub_echo",
        gated,
    });
    registry
}

async fn boot_tool(tag: &str, gated: bool) -> (Harness, nagent_db::Db, Uuid) {
    boot_ex(
        tag,
        Some((stub_registry(gated), vec!["stub_echo".to_string()])),
    )
    .await
}

struct StubLongAgent;

#[async_trait::async_trait]
impl nagent_server::agents::Agent for StubLongAgent {
    fn name(&self) -> &str {
        "stub_long"
    }
    fn description(&self) -> &str {
        "this is a deliberately long description that exceeds the eighty character palette hint limit by a wide margin"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    async fn invoke(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        args: serde_json::Value,
    ) -> Result<String, nagent_server::agents::AgentError> {
        Ok(args.to_string())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_server::agents::ConfirmationDecision {
        nagent_server::agents::ConfirmationDecision::Allow
    }
}

#[tokio::test]
async fn tool_node_palette_hint_is_truncated() {
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    registry.push_agent(StubLongAgent);
    let (h, _store, _user) =
        boot_ex("bp_tool_hint", Some((registry, vec!["stub_long".into()]))).await;

    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/meta/node-types",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let d = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "tool.stub_long")
        .unwrap();
    let hint = d["hint"].as_str().unwrap();
    let prefix = "Run `stub_long` mid-run — ";
    assert!(hint.starts_with(prefix), "{hint}");
    let desc_part = &hint[prefix.len()..];
    assert!(desc_part.ends_with("..."), "{hint}");
    assert!(desc_part.chars().count() <= 80, "{hint}");
}

fn example_registry() -> nagent_server::agents::AgentRegistry {
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    for name in [
        "github_get_pr_files",
        "github_list_notifications",
        "github_create_pr",
        "local_list_files",
        "local_read_file",
        "local_write_file",
        "local_exec",
        "email_list_inbox",
        "email_send",
        "caldav_list_events",
        "shortcut_list_backlog",
    ] {
        registry.push_agent(StubEchoAgent { name, gated: false });
    }
    registry
}

#[tokio::test]
async fn shipped_reference_blueprints_validate() {
    let (h, _store, _user) = boot_ex(
        "bp_examples",
        Some((
            example_registry(),
            vec![
                "github_*".to_string(),
                "local_list_files".to_string(),
                "local_read_file".to_string(),
                "local_write_file".to_string(),
                "local_exec".to_string(),
                "email_*".to_string(),
                "caldav_*".to_string(),
                "shortcut_*".to_string(),
            ],
        )),
    )
    .await;
    for file in [
        "pr-review.json",
        "pr-review-on-event.json",
        "issue-to-pr.json",
        "daily-digest.json",
    ] {
        let path = format!(
            "{}/../../docs/examples/blueprints/{file}",
            env!("CARGO_MANIFEST_DIR")
        );
        let raw = std::fs::read_to_string(&path).expect("read example");
        let body: serde_json::Value = serde_json::from_str(&raw).expect("parse example");
        let (status, resp) = call(&h, "POST", "/api/blueprints", Some(body), Some(&h.bearer)).await;
        assert_eq!(status, StatusCode::CREATED, "{file}: {resp}");
    }
}

#[tokio::test]
async fn daily_digest_validates_with_default_allowlist() {
    let allow = nagent_server::config::BlueprintsConfig::default().tool_agents;
    let (h, _store, _user) = boot_ex("bp_digest_default", Some((example_registry(), allow))).await;
    let path = format!(
        "{}/../../docs/examples/blueprints/daily-digest.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = std::fs::read_to_string(&path).expect("read example");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("parse example");
    let (status, resp) = call(&h, "POST", "/api/blueprints", Some(body), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
}

fn tool_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "hello" } },
            { "id": "tool1", "type": "tool.stub_echo", "name": "call", "position": {"x":300,"y":0},
              "config": { "args": { "text": "{{input}}" } } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":600,"y":0},
              "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "tool1", "to_port": "input" },
            { "id": "e2", "from": "tool1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

#[tokio::test]
async fn tool_node_descriptor_listed_and_run_allowed_without_approval() {
    let (h, _store, _user) = boot_tool("bp_tool_ok", false).await;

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
    assert!(types.contains(&"tool.stub_echo"), "{types:?}");
    let tool_desc = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "tool.stub_echo")
        .unwrap();
    assert_eq!(tool_desc["category"], "tool");
    assert_eq!(tool_desc["input_ports"][0], "input");
    // The agent's parameters schema is exposed so the editor can render
    // a form instead of raw JSON.
    assert_eq!(tool_desc["schema"]["properties"]["text"]["type"], "string");
    assert_eq!(
        tool_desc["schema"]["properties"]["count"]["type"],
        "integer"
    );
    assert_eq!(tool_desc["schema"]["required"][0], "text");
    assert!(
        tool_desc["hint"]
            .as_str()
            .unwrap()
            .starts_with("Run `stub_echo` mid-run"),
        "{}",
        tool_desc["hint"]
    );
    let llm_desc = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "llm.prompt")
        .unwrap();
    assert!(llm_desc["schema"].is_null());

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("toolpipe", tool_graph())),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/toolpipe/run",
        Some(serde_json::json!({ "inputs": {} })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("event: run_started"), "{raw}");
    assert!(!raw.contains("node_awaiting_approval"), "{raw}");
    assert!(raw.contains("event: node_output"), "{raw}");
    assert!(
        raw.contains("\\\"echo\\\":{\\\"text\\\":\\\"hello\\\"}",),
        "{raw}"
    );
    assert!(raw.contains("event: run_finished"), "{raw}");
    assert!(raw.contains("[DONE]"), "{raw}");
}

struct StubTypedSrcAgent;

#[async_trait::async_trait]
impl nagent_server::agents::Agent for StubTypedSrcAgent {
    fn name(&self) -> &str {
        "stub_typed_src"
    }
    fn description(&self) -> &str {
        "returns a fixed envelope carrying a number"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": {} })
    }
    fn output_schema(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "properties": {
                "number": { "type": "integer", "description": "The fixed number." }
            },
            "x-extract": { "number": "/data/number" }
        }))
    }
    async fn invoke(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        _args: serde_json::Value,
    ) -> Result<String, nagent_server::agents::AgentError> {
        Ok(serde_json::json!({ "ok": true, "data": { "number": 42 } }).to_string())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_server::agents::ConfirmationDecision {
        nagent_server::agents::ConfirmationDecision::Allow
    }
}

struct StubTypedDstAgent;

#[async_trait::async_trait]
impl nagent_server::agents::Agent for StubTypedDstAgent {
    fn name(&self) -> &str {
        "stub_typed_dst"
    }
    fn description(&self) -> &str {
        "echoes its args back as JSON"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "number": { "type": "integer", "title": "Number" }
            },
            "required": ["number"]
        })
    }
    async fn invoke(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        args: serde_json::Value,
    ) -> Result<String, nagent_server::agents::AgentError> {
        Ok(serde_json::json!({ "echo": args }).to_string())
    }
    fn requires_confirmation(
        &self,
        _ctx: &nagent_server::agents::UserContext,
        _args: &serde_json::Value,
    ) -> nagent_server::agents::ConfirmationDecision {
        nagent_server::agents::ConfirmationDecision::Allow
    }
}

fn typed_ports_registry() -> nagent_server::agents::AgentRegistry {
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    registry.push_agent(StubTypedSrcAgent);
    registry.push_agent(StubTypedDstAgent);
    registry
}

fn typed_ports_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "src", "type": "tool.stub_typed_src", "name": "finder", "position": {"x":0,"y":0},
              "config": {} },
            { "id": "dst", "type": "tool.stub_typed_dst", "name": "callee", "position": {"x":300,"y":0},
              "config": { "args": {} } }
        ],
        "edges": [
            { "id": "e1", "from": "src", "from_port": "number", "to": "dst", "to_port": "number" }
        ]
    })
}

#[tokio::test]
async fn typed_edge_delivers_a_real_integer_to_the_callee() {
    let (h, _store, _user) = boot_ex(
        "bp_typed",
        Some((
            typed_ports_registry(),
            vec!["stub_typed_src".to_string(), "stub_typed_dst".to_string()],
        )),
    )
    .await;

    // The descriptor wire contract the editor renders pins from: the
    // source exposes the typed output port, the target the typed arg
    // port derived from its parameters schema.
    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/meta/node-types",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let src_desc = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "tool.stub_typed_src")
        .unwrap();
    assert_eq!(src_desc["output_ports"][0]["name"], "number");
    assert_eq!(src_desc["output_ports"][0]["ty"], "number");
    let dst_desc = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["type"] == "tool.stub_typed_dst")
        .unwrap();
    assert_eq!(dst_desc["input_port_types"]["number"], "number");

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("typedpipe", typed_ports_graph())),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/typedpipe/run",
        Some(serde_json::json!({ "inputs": {} })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The callee echoed its args: `number` arrived as the JSON integer
    // 42 — not the stringified "42" the {{port}} template produced
    // before the typed ports.
    assert!(raw.contains("\\\"echo\\\":{\\\"number\\\":42}"), "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
}

/// HL12 plumbing: a text source (`input.text` node / task param)
/// wired onto a Number-typed arg port is parsed into a JSON integer
/// at the edge — the callee receives `42` as a number, never the
/// stringified "42" the central args validator would reject.
#[tokio::test]
async fn text_into_typed_number_port_is_parsed_at_the_edge() {
    let (h, _store, _user) = boot_ex(
        "bp_typed_text",
        Some((typed_ports_registry(), vec!["stub_typed_dst".to_string()])),
    )
    .await;
    let graph = serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "42" } },
            { "id": "dst", "type": "tool.stub_typed_dst", "name": "callee", "position": {"x":300,"y":0},
              "config": { "args": {} } }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "dst", "to_port": "number" }
        ]
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("typedtext", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, raw) = call_raw(
        &h,
        "POST",
        "/api/blueprints/typedtext/run",
        Some(serde_json::json!({ "inputs": {} })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(raw.contains("\\\"echo\\\":{\\\"number\\\":42}"), "{raw}");
    assert!(raw.contains("event: run_finished"), "{raw}");
}

fn auto_pr_registry() -> nagent_server::agents::AgentRegistry {
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    // The dev loop's PR step: gated like the real `github_create_pr`
    // (the real agent forces `draft: true`; the stub only needs the
    // confirmation gate + the name the scoped grant targets).
    registry.push_agent(StubEchoAgent {
        name: "github_create_pr",
        gated: true,
    });
    registry
}

fn auto_pr_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "hello" } },
            { "id": "tool1", "type": "tool.github_create_pr", "name": "create_pr", "position": {"x":300,"y":0},
              "config": { "args": { "text": "{{input}}" } } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":600,"y":0},
              "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "tool1", "to_port": "input" },
            { "id": "e2", "from": "tool1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    })
}

async fn boot_auto_pr(tag: &str) -> (Harness, nagent_db::Db, Uuid) {
    boot_ex(
        tag,
        Some((auto_pr_registry(), vec!["github_create_pr".to_string()])),
    )
    .await
}

async fn create_auto_pr_task(h: &Harness, body: serde_json::Value) -> serde_json::Value {
    let (status, resp) = call(h, "POST", "/api/tasks", Some(body), Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::CREATED, "{resp}");
    resp
}

async fn fire_task_run(h: &Harness, task: &str, bp: &str) -> String {
    let req = HttpRequest::builder()
        .method("POST")
        .uri(format!("/api/tasks/{task}/run"))
        .header(axum::http::header::AUTHORIZATION, &h.bearer)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::json!({}).to_string()))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    drop(resp);
    for _ in 0..50 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/blueprints/{bp}/runs"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if body["count"].as_i64().unwrap_or(0) > 0 {
            return body["data"][0]["id"].as_str().unwrap().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("task run never appeared");
}

#[tokio::test]
async fn scoped_grant_approves_the_pr_step_without_human() {
    let (h, store, user) = boot_auto_pr("bp_autopr").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("autop", auto_pr_graph())),
        Some(&h.bearer),
    )
    .await;
    create_auto_pr_task(
        &h,
        serde_json::json!({
            "name": "devloop",
            "blueprint": "autop",
            "params": {},
        }),
    )
    .await;
    // The HL2 scoped grant — the audited policy foundation the future
    // autonomy surfaces (schedule l3, factory board) wire into. No
    // product surface creates it in v1 (operator decision 2026-12-16:
    // PR creation stays a human-gated blueprint output node); the test
    // stands in for that future writer.
    let task_id = store
        .for_user(user)
        .tasks()
        .get("devloop")
        .await
        .unwrap()
        .expect("task")
        .id;
    assert!(
        store
            .for_user(user)
            .tool_permissions()
            .grant_scoped(task_id, "github_create_pr", None)
            .await
            .unwrap()
    );

    let run_id = fire_task_run(&h, "devloop", "autop").await;
    // The scoped grant skips the park: the run finishes with no
    // pending approval ever existing.
    let run = wait_run_finished(&h, "autop", &run_id).await;
    assert_eq!(run["status"], "ok", "{run}");

    // The autonomous approval is audited on the run's approvals
    // surface: born approved, decided by the scoped grant.
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/blueprints/autop/runs/{run_id}/approvals"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{body}");
    assert_eq!(rows[0]["tool_name"], "github_create_pr");
    assert_eq!(rows[0]["status"], "approved");
    assert_eq!(rows[0]["decided_by"], "scoped_grant");
}

#[tokio::test]
async fn pr_call_parks_without_scoped_grant() {
    // Default behavior: PR creation is a blueprint output node and
    // stays human-gated — with no scoped grant for the task, the call
    // parks.
    let (h, _store, _user) = boot_auto_pr("bp_autopr_nogrant").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("autop", auto_pr_graph())),
        Some(&h.bearer),
    )
    .await;
    create_auto_pr_task(
        &h,
        serde_json::json!({
            "name": "devloop",
            "blueprint": "autop",
            "params": {},
        }),
    )
    .await;
    let run_id = fire_task_run(&h, "devloop", "autop").await;
    let approval = wait_approval(&h, "autop", &run_id).await;
    assert_eq!(approval["tool_name"], "github_create_pr");
    assert_eq!(approval["decided_by"], serde_json::Value::Null);
    let (status, body) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/autop/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = wait_run_finished(&h, "autop", &run_id).await;
    assert_eq!(run["status"], "ok", "{run}");
}

#[tokio::test]
async fn require_green_ci_withholds_scoped_auto_approval() {
    let (h, store, user) = boot_auto_pr("bp_autopr_ci").await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("autop", auto_pr_graph())),
        Some(&h.bearer),
    )
    .await;
    create_auto_pr_task(
        &h,
        serde_json::json!({
            "name": "devloop",
            "blueprint": "autop",
            "params": {},
            "require_green_ci": true,
        }),
    )
    .await;
    let task_id = store
        .for_user(user)
        .tasks()
        .get("devloop")
        .await
        .unwrap()
        .expect("task")
        .id;
    assert!(
        store
            .for_user(user)
            .tool_permissions()
            .grant_scoped(task_id, "github_create_pr", None)
            .await
            .unwrap()
    );
    let run_id = fire_task_run(&h, "devloop", "autop").await;
    // The head branch is not human-pushed yet at approval time, so CI
    // cannot be verified: the scoped grant fails closed to the human.
    let approval = wait_approval(&h, "autop", &run_id).await;
    assert_eq!(approval["tool_name"], "github_create_pr");
    assert_eq!(approval["decided_by"], serde_json::Value::Null);
}

async fn fire_run(h: &Harness, name: &str) -> String {
    let req = HttpRequest::builder()
        .method("POST")
        .uri(format!("/api/blueprints/{name}/run"))
        .header(axum::http::header::AUTHORIZATION, &h.bearer)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::json!({ "inputs": {} }).to_string()))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    drop(resp);
    for _ in 0..50 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/blueprints/{name}/runs"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if body["count"].as_i64().unwrap_or(0) > 0 {
            return body["data"][0]["id"].as_str().unwrap().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run row never appeared");
}

async fn wait_approval(h: &Harness, name: &str, run_id: &str) -> serde_json::Value {
    for _ in 0..50 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/blueprints/{name}/runs/{run_id}/approvals"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if let Some(row) = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["status"] == "pending")
        {
            return row.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no pending approval row appeared");
}

async fn wait_run_finished(h: &Harness, name: &str, run_id: &str) -> serde_json::Value {
    for _ in 0..100 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/blueprints/{name}/runs/{run_id}"),
            None,
            Some(&h.bearer),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let s = body["status"].as_str().unwrap_or("");
        if s == "ok" || s == "failed" {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run never finished");
}

#[tokio::test]
async fn gated_tool_node_parks_then_approve_completes_run() {
    let (h, _store, _user) = boot_tool("bp_tool_park", true).await;
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("gated", tool_graph())),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let run_id = fire_run(&h, "gated").await;
    let approval = wait_approval(&h, "gated", &run_id).await;
    assert_eq!(approval["tool_name"], "stub_echo");
    assert_eq!(approval["run_id"], run_id);
    assert!(approval["args_summary"].as_str().unwrap().contains("hello"));

    let (status, body) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/gated/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "approved");

    let run = wait_run_finished(&h, "gated", &run_id).await;
    assert_eq!(run["status"], "ok", "{run}");
    assert!(
        run["result"]["outputs"]["o1"]["text"]
            .as_str()
            .unwrap()
            .contains("hello"),
        "{run}"
    );

    let (status, _) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/gated/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "denied" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn gated_tool_node_denied_fails_run() {
    let (h, _store, _user) = boot_tool("bp_tool_deny", true).await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("gated2", tool_graph())),
        Some(&h.bearer),
    )
    .await;
    let run_id = fire_run(&h, "gated2").await;
    let approval = wait_approval(&h, "gated2", &run_id).await;
    let (status, body) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/gated2/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "denied" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "denied");

    let run = wait_run_finished(&h, "gated2", &run_id).await;
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run["error"].as_str().unwrap().contains("denied"), "{run}");
}

/// Plan P1-7: invalid tool arguments fail in `resolve_tool_agent` —
/// before a pending-approval row is created — and the run fails with
/// the validator's safe summary. Valid calls are unaffected (covered
/// by `gated_tool_node_parks_then_approve_completes_run`).
#[tokio::test]
async fn invalid_tool_args_fail_before_approval_creation() {
    let (h, _store, _user) = boot_tool("bp_tool_invalid", true).await;
    // Same shape as `tool_graph()`, but the tool node omits the
    // required `text` argument.
    let graph = serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "hello" } },
            { "id": "tool1", "type": "tool.stub_echo", "name": "call", "position": {"x":300,"y":0},
              "config": { "args": { "count": 5 } } },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":600,"y":0},
              "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "t1", "from_port": "out", "to": "tool1", "to_port": "input" },
            { "id": "e2", "from": "tool1", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("invalid_args", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let run_id = fire_run(&h, "invalid_args").await;
    let run = wait_run_finished(&h, "invalid_args", &run_id).await;
    assert_eq!(run["status"], "failed", "{run}");
    let err = run["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("required"),
        "the run must fail with the validator's safe summary: {err}"
    );

    // The run failed before any pending-approval row was created.
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/blueprints/invalid_args/runs/{run_id}/approvals"),
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["data"].as_array().unwrap().is_empty(),
        "no approval row may exist for an invalid tool call: {body}"
    );
}

/// Plan P1-7: the `input.*` providers validate the arguments they
/// build from the node config against the target agent's schema
/// before invoking it — a drifted schema fails the node without ever
/// reaching the provider agent.
#[tokio::test]
async fn invalid_input_provider_args_never_reach_the_agent() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Drifted stand-in for `email_list_inbox`: it requires a
    /// `channel` argument the `input.email_inbox` provider never
    /// builds (the provider builds `folder` / `limit` / `since`), so
    /// the provider's args can only fail this schema.
    struct StubEmailInbox {
        invoke_count: std::sync::Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl nagent_server::agents::Agent for StubEmailInbox {
        fn name(&self) -> &str {
            "email_list_inbox"
        }
        fn description(&self) -> &str {
            "stub: drifted input provider target"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {},
                "required": ["channel"],
                "additionalProperties": false,
            })
        }
        async fn invoke(
            &self,
            _ctx: &nagent_server::agents::UserContext,
            _args: serde_json::Value,
        ) -> Result<String, nagent_server::agents::AgentError> {
            self.invoke_count.fetch_add(1, Ordering::SeqCst);
            Ok("{}".into())
        }
        fn requires_confirmation(
            &self,
            _ctx: &nagent_server::agents::UserContext,
            _args: &serde_json::Value,
        ) -> nagent_server::agents::ConfirmationDecision {
            nagent_server::agents::ConfirmationDecision::Allow
        }
    }

    let invoke_count = std::sync::Arc::new(AtomicUsize::new(0));
    let mut registry = nagent_server::agents::AgentRegistry::empty();
    registry.push_agent(StubEmailInbox {
        invoke_count: std::sync::Arc::clone(&invoke_count),
    });
    let (h, _store, _user) = boot_ex("bp_input_invalid", Some((registry, vec![]))).await;

    let graph = serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "in", "type": "input.email_inbox", "name": "inbox", "position": {"x":0,"y":0},
              "config": {} },
            { "id": "o1", "type": "output.text", "name": "out", "position": {"x":300,"y":0},
              "config": {} }
        ],
        "edges": [
            { "id": "e1", "from": "in", "from_port": "out", "to": "o1", "to_port": "in" }
        ]
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("input_invalid", graph)),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let run_id = fire_run(&h, "input_invalid").await;
    let run = wait_run_finished(&h, "input_invalid", &run_id).await;
    assert_eq!(run["status"], "failed", "{run}");
    let err = run["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("invalid arguments") || err.contains("required"),
        "the node must fail with the validator's safe summary: {err}"
    );
    assert_eq!(
        invoke_count.load(Ordering::SeqCst),
        0,
        "the provider agent must never be invoked with schema-invalid args"
    );
}

#[tokio::test]
async fn tool_node_not_allowlisted_is_rejected_at_save() {
    let (h, _store, _user) = boot_ex(
        "bp_tool_noallow",
        Some((stub_registry(false), vec!["other_*".to_string()])),
    )
    .await;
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
    assert!(!types.contains(&"tool.stub_echo"), "{types:?}");

    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("nope", tool_graph())),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("tool.stub_echo"), "{body}");
}

#[tokio::test]
async fn approval_endpoints_are_scoped_to_the_owner() {
    let (h, store, _user) = boot_tool("bp_tool_scope", true).await;
    call(
        &h,
        "POST",
        "/api/blueprints",
        Some(bp_body("scoped", tool_graph())),
        Some(&h.bearer),
    )
    .await;
    let run_id = fire_run(&h, "scoped").await;
    let approval = wait_approval(&h, "scoped", &run_id).await;

    let other_id = store
        .admin()
        .users
        .create("other2@example.com", "Other", "local", Some(b"hash"))
        .await
        .unwrap();
    let other_session = store
        .admin()
        .sessions
        .create(other_id, Duration::from_secs(3600), None, None)
        .await
        .unwrap();
    let other_bearer = format!("Bearer {}", other_session.plaintext_token.clone().unwrap());

    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/blueprints/scoped/runs/{run_id}/approvals"),
        None,
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/scoped/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/scoped/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "maybe" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn blueprint_export_returns_portable_json() {
    let (h, _store, _uid) = boot("bp_export").await;
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": "export-test",
            "description": "test blueprint for export",
            "graph": { "version": 1, "nodes": [], "edges": [] },
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = call(
        &h,
        "GET",
        "/api/blueprints/export-test/export",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "export-test");
    assert_eq!(body["description"], "test blueprint for export");
    assert!(body["graph"].is_object());
    // Portable format: no server-side fields.
    assert!(
        body.get("id").is_none(),
        "export must not carry the internal id"
    );
    assert!(
        body.get("created_at").is_none(),
        "export must not carry created_at"
    );
    assert!(
        body.get("updated_at").is_none(),
        "export must not carry updated_at"
    );
    assert!(
        body.get("position").is_none(),
        "export must not carry position"
    );
}

#[tokio::test]
async fn blueprint_import_creates_from_exported_json() {
    let (h, _store, _uid) = boot("bp_import").await;
    let import_body = serde_json::json!({
        "name": "imported-bp",
        "description": "imported from file",
        "graph": { "version": 1, "nodes": [], "edges": [] },
    });
    let (status, body) = call(
        &h,
        "POST",
        "/api/blueprints/import",
        Some(import_body.clone()),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "imported-bp");

    // Importing the same name again → 409.
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints/import",
        Some(import_body),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn blueprint_export_cross_user_is_404() {
    let (h, store, _uid) = boot("bp_export_xuser").await;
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
        other_session
            .plaintext_token
            .clone()
            .expect("plaintext token")
    );

    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": "private-bp",
            "description": "secret",
            "graph": { "version": 1, "nodes": [], "edges": [] },
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Second user tries to export it → 404.
    let (status, _) = call(
        &h,
        "GET",
        "/api/blueprints/private-bp/export",
        None,
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn blueprint_import_validates_graph() {
    let (h, _store, _uid) = boot("bp_import_badgraph").await;
    let bad_body = serde_json::json!({
        "name": "bad-graph",
        "description": "invalid graph",
        "graph": { "version": 1, "nodes": "not-an-array", "edges": [] },
    });
    let (status, _) = call(
        &h,
        "POST",
        "/api/blueprints/import",
        Some(bad_body),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
