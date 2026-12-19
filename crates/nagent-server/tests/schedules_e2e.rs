//! End-to-end tests for the scheduler surface(the baseline migration): `GET /api/schedules`,
//! `GET/PUT/DELETE /api/tasks/{name}/schedule`,
//! `POST /api/tasks/{name}/schedule/run-now`, and the boot supervisor's
//! `tick_once` claiming a due schedule into a headless
//! (`source = "schedule"`) run.
//!
//! A schedule binds to a TASK (which carries the stored `params`), so
//! the tests create a blueprint + task through the blueprints router
//! first, then drive the schedule routes mounted next to it.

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
    state: Arc<nagent_server::state::AppState>,
    store: nagent_db::Db,
    user_id: Uuid,
}

async fn boot(tag: &str) -> Harness {
    boot_with(tag, None).await
}

async fn boot_with(
    tag: &str,
    extra: Option<(nagent_server::agents::AgentRegistry, Vec<String>)>,
) -> Harness {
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
    assert!(
        state.scheduler.is_some(),
        "scheduler state must be wired when blueprints are wired"
    );

    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::blueprints::routes::build_blueprints_router(state.clone())
        .merge(nagent_server::scheduler::routes::build_scheduler_router(
            state.clone(),
        ))
        .layer(auth_layer)
        .with_state(state.clone());

    Harness {
        app,
        bearer,
        state,
        store,
        user_id,
    }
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

fn tool_graph() -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "nodes": [
            { "id": "t1", "type": "input.text", "name": "input", "position": {"x":0,"y":0},
              "config": { "text": "digest-body" } },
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

struct StubEchoAgent {
    gated: bool,
}

#[async_trait::async_trait]
impl nagent_server::agents::Agent for StubEchoAgent {
    fn name(&self) -> &str {
        "stub_echo"
    }
    fn description(&self) -> &str {
        "echoes its args back as JSON"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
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
    registry.push_agent(StubEchoAgent { gated });
    registry
}

async fn make_tool_task(h: &Harness, bp_name: &str, task_name: &str) {
    let (status, body) = call(
        h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": bp_name,
            "description": "desc",
            "graph": tool_graph()
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create blueprint: {body}");
    let (status, body) = call(
        h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({
            "name": task_name,
            "blueprint": bp_name,
            "params": { "t1": { "text": "digest-body" } }
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create task: {body}");
}

async fn wait_pending_approval(h: &Harness, bp_name: &str, run_id: Uuid) -> serde_json::Value {
    for _ in 0..100 {
        let (status, body) = call(
            h,
            "GET",
            &format!("/api/blueprints/{bp_name}/runs/{run_id}/approvals"),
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
    panic!("no pending approval row appeared for run {run_id}");
}

async fn wait_chat_report(
    h: &Harness,
    session_id: Uuid,
) -> nagent_db::chat_messages::MessageRecord {
    for _ in 0..100 {
        let msgs = h
            .store
            .for_user(h.user_id)
            .chat_messages()
            .list(session_id)
            .await
            .expect("list messages");
        if let Some(m) = msgs.iter().find(|m| m.role == "assistant") {
            return m.clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no chat report posted to session {session_id}");
}

async fn make_task(h: &Harness, bp_name: &str, task_name: &str) {
    let (status, body) = call(
        h,
        "POST",
        "/api/blueprints",
        Some(serde_json::json!({
            "name": bp_name,
            "description": "desc",
            "graph": text_graph("hello schedule")
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create blueprint: {body}");
    let (status, body) = call(
        h,
        "POST",
        "/api/tasks",
        Some(serde_json::json!({
            "name": task_name,
            "blueprint": bp_name,
            "params": { "t1": { "text": "scheduled hello" } }
        })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create task: {body}");
}

async fn put_schedule(h: &Harness, task: &str, cron: &str) -> (StatusCode, serde_json::Value) {
    call(
        h,
        "PUT",
        &format!("/api/tasks/{task}/schedule"),
        Some(serde_json::json!({ "cron": cron })),
        Some(&h.bearer),
    )
    .await
}

async fn wait_for_scheduled_run(h: &Harness, schedule_id: Uuid) -> nagent_db::BlueprintRunRow {
    for _ in 0..100 {
        let runs = h
            .store
            .for_user(h.user_id)
            .blueprints()
            .list_recent_runs(50)
            .await
            .expect("list runs");
        for r in runs {
            if r.source == "schedule" {
                let full = h
                    .store
                    .for_user(h.user_id)
                    .blueprints()
                    .get_run(r.blueprint_id, r.id)
                    .await
                    .expect("get run")
                    .expect("run row");
                if full.schedule_id == Some(schedule_id) && full.status != "running" {
                    return full;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no finished scheduled run appeared for schedule {schedule_id}");
}

#[tokio::test]
async fn schedules_auth_gating_and_crud() {
    let h = boot("sched_crud").await;

    let (status, _) = call(&h, "GET", "/api/schedules", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(&h, "GET", "/api/schedules", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);

    let (status, _) = put_schedule(&h, "nope", "0 9 * * *").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    make_task(&h, "digest", "daily").await;

    let (status, body) = put_schedule(&h, "daily", "not a cron").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("cron"), "{body}");

    let (status, body) = put_schedule(&h, "daily", "* * * * *").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("minimum interval"), "{body}");

    let (status, _) = call(
        &h,
        "PUT",
        "/api/tasks/daily/schedule",
        Some(serde_json::json!({ "cron": "0 9 * * *", "autonomy": "l9" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &h,
        "PUT",
        "/api/tasks/daily/schedule",
        Some(serde_json::json!({ "cron": "0 9 * * *", "report": "sms" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = put_schedule(&h, "daily", "0 9 * * *").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], true);
    let sched = &body["schedule"];
    assert_eq!(sched["task"], "daily");
    assert_eq!(sched["cron"], "0 9 * * *");
    assert_eq!(sched["enabled"], true);
    assert_eq!(sched["autonomy"], "l2");
    assert_eq!(sched["report"], "chat_session");
    let next: String = sched["next_run_at"].as_str().expect("next_run_at").into();
    assert!(
        next > chrono::Utc::now().to_rfc3339(),
        "next_run_at must be future: {next}"
    );

    let (status, body) = call(
        &h,
        "GET",
        "/api/tasks/daily/schedule",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cron"], "0 9 * * *");

    let (status, body) = put_schedule(&h, "daily", "30 8 * * 1-5").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], false);
    assert_eq!(body["schedule"]["cron"], "30 8 * * 1-5");
    let (status, body) = call(&h, "GET", "/api/schedules", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);

    let (status, _) = call(
        &h,
        "DELETE",
        "/api/tasks/daily/schedule",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &h,
        "GET",
        "/api/tasks/daily/schedule",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn run_now_triggers_headless_run_with_source_schedule() {
    let h = boot("sched_runnow").await;
    make_task(&h, "pr-review", "review").await;
    let (status, body) = put_schedule(&h, "review", "0 9 * * *").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let schedule_id = Uuid::parse_str(body["schedule"]["id"].as_str().unwrap()).unwrap();

    make_task(&h, "other-bp", "nosched").await;
    let (status, _) = call(
        &h,
        "POST",
        "/api/tasks/nosched/schedule/run-now",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks/review/schedule/run-now",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = Uuid::parse_str(body["run_id"].as_str().unwrap()).unwrap();
    assert_eq!(body["source"], "schedule");

    let run = wait_for_scheduled_run(&h, schedule_id).await;
    assert_eq!(run.id, run_id);
    assert_eq!(run.status, "ok", "run error: {:?}", run.error);
    assert_eq!(run.source, "schedule");
    assert_eq!(run.schedule_id, Some(schedule_id));
    let inputs: serde_json::Value = serde_json::from_str(&run.inputs).unwrap();
    assert_eq!(inputs["t1"], "scheduled hello");
    let result: serde_json::Value = serde_json::from_str(run.result.as_deref().unwrap()).unwrap();
    assert_eq!(
        result["outputs"]["o1"]["text"], "scheduled hello",
        "task params must flow into the scheduled run"
    );

    let sched = h
        .store
        .for_user(h.user_id)
        .schedules()
        .list()
        .await
        .unwrap();
    assert_eq!(sched.len(), 1);
    assert!(sched[0].next_run_at > chrono::Utc::now());
}

#[tokio::test]
async fn supervisor_tick_claims_due_schedule_and_runs_headless() {
    let h = boot("sched_tick").await;
    make_task(&h, "digest", "daily").await;
    let task = h
        .store
        .for_user(h.user_id)
        .tasks()
        .get("daily")
        .await
        .unwrap()
        .expect("task");

    let past = chrono::Utc::now() - chrono::Duration::minutes(2);
    let sched = h
        .store
        .admin()
        .schedules
        .create(
            h.user_id,
            nagent_db::NewSchedule {
                task_id: task.id,
                cron: "0 9 * * *".to_string(),
                enabled: true,
                autonomy: "l2".to_string(),
                report: "chat_session".to_string(),
                next_run_at: past,
            },
        )
        .await
        .expect("create schedule row");

    let claimed = nagent_server::scheduler::supervisor::tick_once(
        h.state.scheduler.as_ref().expect("scheduler state"),
    )
    .await
    .expect("tick");
    assert_eq!(claimed, 1);

    let after = h
        .store
        .admin()
        .schedules
        .get_by_id(sched.id)
        .await
        .unwrap()
        .expect("schedule row");
    assert!(
        after.next_run_at > chrono::Utc::now(),
        "claim must advance next_run_at to the future: {}",
        after.next_run_at
    );

    let run = wait_for_scheduled_run(&h, sched.id).await;
    assert_eq!(run.status, "ok", "run error: {:?}", run.error);
    assert_eq!(run.source, "schedule");
    assert_eq!(run.schedule_id, Some(sched.id));

    let after2 = h
        .store
        .admin()
        .schedules
        .get_by_id(sched.id)
        .await
        .unwrap()
        .expect("schedule row");
    assert_eq!(after2.last_run_id, Some(run.id));
    assert!(after2.last_run_at.is_some());

    let claimed = nagent_server::scheduler::supervisor::tick_once(
        h.state.scheduler.as_ref().expect("scheduler state"),
    )
    .await
    .expect("tick");
    assert_eq!(claimed, 0);
}

#[tokio::test]
async fn schedules_are_per_user() {
    let h = boot("sched_multi").await;
    make_task(&h, "digest", "daily").await;
    let (status, body) = put_schedule(&h, "daily", "0 9 * * *").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let other_id = h
        .store
        .admin()
        .users
        .create("other@example.com", "O", "local", Some(b"hash"))
        .await
        .unwrap();
    let other_session = h
        .store
        .admin()
        .sessions
        .create(other_id, Duration::from_secs(3600), None, None)
        .await
        .unwrap();
    let other_bearer = format!(
        "Bearer {}",
        other_session.plaintext_token.clone().expect("token")
    );

    let (status, body) = call(&h, "GET", "/api/schedules", None, Some(&other_bearer)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 0);
    let (status, _) = call(
        &h,
        "GET",
        "/api/tasks/daily/schedule",
        None,
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "PUT",
        "/api/tasks/daily/schedule",
        Some(serde_json::json!({ "cron": "0 10 * * *" })),
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "DELETE",
        "/api/tasks/daily/schedule",
        None,
        Some(&other_bearer),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &h,
        "GET",
        "/api/tasks/daily/schedule",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cron"], "0 9 * * *");
}

/// A scheduled task MAY use allowlisted `tool.*` nodes; a gated
/// call in the headless run parks on `pending_approvals`, is decided
/// through the run's approve route, and the finished run's report is
/// posted to the user's chat session (`report = "chat_session"`).
#[tokio::test]
async fn scheduled_tool_node_parks_decides_and_reports_to_chat() {
    let h = boot_with(
        "sched_tool_ok",
        Some((stub_registry(true), vec!["stub_echo".to_string()])),
    )
    .await;
    make_tool_task(&h, "digest", "daily").await;

    let (status, body) = put_schedule(&h, "daily", "0 9 * * *").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let schedule_id = Uuid::parse_str(body["schedule"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(body["schedule"]["report"], "chat_session");

    let session_id = Uuid::new_v4();
    h.store
        .for_user(h.user_id)
        .chat_sessions()
        .bind(session_id)
        .await
        .expect("bind chat session");

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks/daily/schedule/run-now",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run_id = Uuid::parse_str(body["run_id"].as_str().unwrap()).unwrap();

    let approval = wait_pending_approval(&h, "digest", run_id).await;
    assert_eq!(approval["tool_name"], "stub_echo");
    assert_eq!(approval["run_id"].as_str().unwrap(), run_id.to_string());

    let (status, body) = call(
        &h,
        "POST",
        &format!(
            "/api/blueprints/digest/runs/{run_id}/approvals/{}",
            approval["id"].as_str().unwrap()
        ),
        Some(serde_json::json!({ "decision": "approved" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let run = wait_for_scheduled_run(&h, schedule_id).await;
    assert_eq!(run.status, "ok", "run error: {:?}", run.error);
    let result: serde_json::Value = serde_json::from_str(run.result.as_deref().unwrap()).unwrap();
    assert!(
        result["outputs"]["o1"]["text"]
            .as_str()
            .unwrap()
            .contains("digest-body"),
        "{result}"
    );

    let msg = wait_chat_report(&h, session_id).await;
    assert!(
        msg.content.contains("Scheduled run `daily`"),
        "{}",
        msg.content
    );
    assert!(msg.content.contains("digest-body"), "{}", msg.content);
    assert_eq!(msg.model.as_deref(), Some("blueprint:daily"));
}

/// Fail-closed: a `tool.*` node whose agent is NOT in
/// `[blueprints].tool_agents` is rejected at schedule time with a
/// targeted 400 (the blueprint row is inserted directly because the
/// blueprints API would already refuse to save such a graph under
/// this allowlist).
#[tokio::test]
async fn scheduled_task_rejects_non_allowlisted_tool_node() {
    let h = boot_with(
        "sched_tool_rej",
        Some((stub_registry(false), vec!["other_*".to_string()])),
    )
    .await;
    let bp = h
        .store
        .for_user(h.user_id)
        .blueprints()
        .create(nagent_db::NewBlueprint {
            name: "ghost".to_string(),
            description: "tool graph saved under a different allowlist".to_string(),
            graph: tool_graph().to_string(),
            skills: None,
        })
        .await
        .expect("insert blueprint");
    h.store
        .for_user(h.user_id)
        .tasks()
        .create(nagent_db::NewTask {
            name: "ghost-task".to_string(),
            blueprint_id: bp.id,
            params: "{}".to_string(),
            sandbox_id: None,
            require_green_ci: false,
        })
        .await
        .expect("insert task");

    let (status, body) = put_schedule(&h, "ghost-task", "0 9 * * *").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let text = body.to_string();
    assert!(text.contains("tool.stub_echo"), "{text}");
    assert!(text.contains("not allowlisted"), "{text}");
}

#[tokio::test]
async fn report_none_skips_chat_delivery() {
    let h = boot_with(
        "sched_tool_none",
        Some((stub_registry(false), vec!["stub_echo".to_string()])),
    )
    .await;
    make_tool_task(&h, "quiet", "nightly").await;
    let (status, body) = call(
        &h,
        "PUT",
        "/api/tasks/nightly/schedule",
        Some(serde_json::json!({ "cron": "0 9 * * *", "report": "none" })),
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let schedule_id = Uuid::parse_str(body["schedule"]["id"].as_str().unwrap()).unwrap();

    let session_id = Uuid::new_v4();
    h.store
        .for_user(h.user_id)
        .chat_sessions()
        .bind(session_id)
        .await
        .expect("bind chat session");

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks/nightly/schedule/run-now",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let run = wait_for_scheduled_run(&h, schedule_id).await;
    assert_eq!(run.status, "ok", "run error: {:?}", run.error);

    tokio::time::sleep(Duration::from_millis(300)).await;
    let msgs = h
        .store
        .for_user(h.user_id)
        .chat_messages()
        .list(session_id)
        .await
        .expect("list messages");
    assert!(msgs.is_empty(), "report=none must not post: {msgs:?}");
}

/// L2 daily brief: a
/// scheduled run with `report = "chat_session"` broadcasts a
/// `schedule_report` event through the shared push hub (so an open tab
/// gets the browser notification + view-only bubble) in addition to
/// persisting the report as a chat message.
#[tokio::test]
async fn scheduled_report_broadcasts_schedule_report_event() {
    let h = boot("sched_push").await;
    make_task(&h, "briefbp", "brief").await;
    let (status, body) = put_schedule(&h, "brief", "0 8 * * *").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["schedule"]["report"], "chat_session");

    let session_id = Uuid::new_v4();
    h.store
        .for_user(h.user_id)
        .chat_sessions()
        .bind(session_id)
        .await
        .expect("bind chat session");

    // Subscribe to the shared hub before triggering the run.
    let reminders = h.state.reminders.as_ref().expect("reminders wired");
    let mut rx = reminders.hub.subscribe(h.user_id);

    let (status, body) = call(
        &h,
        "POST",
        "/api/tasks/brief/schedule/run-now",
        None,
        Some(&h.bearer),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let evt = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("timed out waiting for the schedule_report broadcast")
        .expect("hub channel closed unexpectedly");
    match evt {
        nagent_server::reminders::hub::ServerEvent::ScheduleReport {
            task,
            session_id: sid,
            body,
            ..
        } => {
            assert_eq!(task, "brief");
            assert_eq!(sid, session_id);
            assert!(body.contains("Scheduled run `brief`"), "{body}");
        }
        other => panic!("expected schedule_report, got {other:?}"),
    }

    // The durable copy is the persisted chat message.
    let msg = wait_chat_report(&h, session_id).await;
    assert_eq!(msg.model.as_deref(), Some("blueprint:brief"));
    assert!(msg.content.contains("Scheduled run `brief`"));
}

#[tokio::test]
async fn schedule_digests_expose_the_latest_run_digest() {
    let h = boot("bp_digests").await;
    make_task(&h, "brief", "daily").await;
    let (status, body) = put_schedule(&h, "daily", "0 7 * * *").await;
    assert!(status.is_success(), "put schedule: {body}");

    // No run yet: the schedule is listed with an empty digest.
    let (status, body) = call(&h, "GET", "/api/schedules/digests", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], serde_json::json!(1));
    assert_eq!(body["data"][0]["task"], serde_json::json!("daily"));
    assert_eq!(body["data"][0]["blueprint"], serde_json::json!("brief"));
    assert!(body["data"][0]["run_id"].is_null(), "{body}");
    assert_eq!(body["data"][0]["digest"], serde_json::json!(""));

    // A finished run of the blueprint feeds the digest (any source).
    let scoped = h.store.for_user(h.user_id);
    let bp = scoped
        .blueprints()
        .get("brief")
        .await
        .expect("get blueprint")
        .expect("blueprint row");
    let run = scoped
        .blueprints()
        .start_run(nagent_db::NewBlueprintRun {
            blueprint_id: bp.id,
            inputs: "{}".into(),
            source: "manual".into(),
            schedule_id: None,
            webhook_event_id: None,
            sandbox_id: None,
        })
        .await
        .expect("start run");
    let result = serde_json::json!({
        "outputs": { "o1": { "text": "the daily digest", "meta": {} } },
        "warnings": []
    })
    .to_string();
    scoped
        .blueprints()
        .finish_run(run.id, "ok", Some(&result), None)
        .await
        .expect("finish run");

    let (status, body) = call(&h, "GET", "/api/schedules/digests", None, Some(&h.bearer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"][0]["run_id"],
        serde_json::json!(run.id.to_string())
    );
    assert_eq!(body["data"][0]["status"], serde_json::json!("ok"));
    assert_eq!(
        body["data"][0]["digest"],
        serde_json::json!("the daily digest")
    );
}
