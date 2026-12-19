//! End-to-end test for the `task_spawn` scoped-delegation agent
//! (the safe first step of
//! subtask isolation).
//!
//! The contract under test, end to end through `/v1/chat/completions`
//! with a mock upstream:
//!
//! 1. **The spawn parks**: `task_spawn` always requires per-call
//!    approval (no session or permanent override), so the first turn
//!    halts on `needs_approval` + `round_paused` and the agent never
//!    runs unattended.
//! 2. **The approved spawn runs a nested, isolated loop**: the
//!    `[APPROVE:…]` intercept runs the agent, whose nested loop is a
//!    non-streaming completion against the SAME resolved upstream —
//!    with its own system prompt, the task as its only context, and
//!    the read-only tool surface (never `task_spawn` itself: the
//!    depth cap of 1 is structural).
//! 3. **The report folds back fenced**: the subtask's final text
//!    returns as ONE `tool` result wrapped in
//!    `<untrusted_input source="task_spawn">`, spliced into the
//!    parent history (sentinel stripped), and the parent turn
//!    continues from it.
//!
//! Auth stays off (the `round_halts.rs` pattern): the turn is
//! unbound, nothing persists, and the permission store is the
//! in-memory one keyed by the header session id.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::post;
use nagent_server::config::{
    AgentConfig, LlmAuthMode, LlmConfig, LlmProvider, RateLimitConfig, TrustedProxiesConfig,
};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::testing::app_state;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

const TASK: &str = "Investigate whether the repository contains TODO comments.";
const REPORT: &str = "SUBTASK-REPORT-OK: no TODO comments found.";

/// Mock upstream with three call shapes:
/// - streaming call #0 (turn 1): emits the `task_spawn` tool call →
///   the loop parks on the approval gate;
/// - non-streaming call (the nested subtask round): answers with the
///   subtask's final report — no tool calls, so the nested loop
///   finishes in one round;
/// - streaming call #1 (turn 2, after the intercept spliced the
///   report into the history): the parent's continuation.
///
/// `tool_arguments` is the exact arguments object the turn-1 tool
/// call carries (the existing test passes just `task`; the model
/// selection test adds `model`).
async fn spawn_upstream(tool_arguments: Value) -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_inner = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&captured_inner);
            let tool_arguments = tool_arguments.clone();
            async move {
                let parsed: Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                captured.lock().await.push(parsed.clone());
                let streaming = parsed
                    .get("stream")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !streaming {
                    // The nested subtask round: one final answer.
                    let body = json!({
                        "id": "sub",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": REPORT },
                            "finish_reason": "stop"
                        }]
                    });
                    return (
                        StatusCode::OK,
                        [(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/json"),
                        )],
                        body.to_string(),
                    );
                }
                let n = captured
                    .lock()
                    .await
                    .iter()
                    .filter(|v| {
                        v.get("stream").and_then(Value::as_bool) == Some(true)
                    })
                    .count();
                let sse = if n == 1 {
                    // Turn 1 round 0: the model delegates.
                    let call = json!({
                        "id": "1",
                        "object": "chat.completion.chunk",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_ts1",
                                    "type": "function",
                                    "function": {
                                        "name": "task_spawn",
                                        "arguments": tool_arguments.to_string(),
                                    }
                                }]
                            },
                            "finish_reason": null,
                        }]
                    });
                    let done = json!({
                        "id": "1",
                        "object": "chat.completion.chunk",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
                    });
                    format!("event: message\ndata: {call}\n\ndata: {done}\n\ndata: [DONE]\n\n")
                } else {
                    // Turn 2 round 0 (post-approval): the parent
                    // continues from the fenced report.
                    concat!(
                        "data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"PARENT-CONTINUED\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n",
                    )
                    .to_string()
                };
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    sse,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), captured)
}

fn make_server_cfg(upstream_url: String) -> nagent_server::Config {
    nagent_server::Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        limits: nagent_server::config::LimitsConfig::default(),
        rate_limit: RateLimitConfig::default(),
        trusted_proxies: TrustedProxiesConfig::default(),
        chat: nagent_server::config::ChatConfig::default(),
        llm: LlmConfig {
            enabled: true,
            base_url: upstream_url,
            default_model: "llama3.1".into(),
            visible_models: "\"all\"".into(),
            api_key: None,
            inbound_auth_key: None,
            auth_mode: LlmAuthMode::Forward,
            request_timeout: Duration::from_secs(120),
            cors_allow_origins: vec![],
            system_prompt: None,
            allow_user_location: true,
            allow_user_timezone: true,
            allow_user_reply_language: true,
            allow_user_memory: true,
            allow_user_shortcut_language: true,
            allow_user_skills: true,
            allow_permanent_tool_permissions: true,
            llm_max_tool_rounds: 4,
            llm_max_auto_continues: 0,
            ollama_num_predict: None,
            ollama_num_ctx: None,
            provider: LlmProvider::Ollama,
            max_tokens: None,
            tool_debug_log_path: None,
            tool_debug_max_field_bytes: 4096,
            context_usage_in_ui: true,
            auto_compact: false,
            auto_compact_threshold_pct: 95,
            compact_summary_max_tokens: 2048,
            model_context_lengths: std::collections::BTreeMap::new(),
            context_keep_last_messages: 8,
            max_context_retries: 2,
            max_compactions_per_turn: 3,
            max_retries: 2,
            retry_backoff_ms: 500,
            tool_prompt_summarize: true,
            tool_prompt_max_chars: 8000,
            context_warn_pct: 80,
            subtask_model: None,
            subtask_models_allowlist: Vec::new(),
            prompt_presets_dir: None,
            reasoning_models: Vec::new(),
            reasoning_default: nagent_server::config::ReasoningDefaultLevel::default(),
        },
        agents: AgentConfig::default(),
        auth: nagent_server::config::AuthConfig::default(),
        documents: nagent_server::config::DocumentsConfig::default(),
        blueprints: nagent_server::config::BlueprintsConfig::default(),
        scheduler: nagent_server::config::SchedulerConfig::default(),
        monitors: nagent_server::config::MonitorsConfig::default(),
        specs: nagent_server::config::SpecsConfig::default(),
        consolidation: nagent_server::config::ConsolidationConfig::default(),
        webhooks: nagent_server::config::WebhooksConfig::default(),
        outbound_webhooks: nagent_server::config::OutboundWebhooksConfig::default(),
        allowed_origins: nagent_server::config::AllowedOriginsConfig::default(),
        x_oauth: nagent_server::config::XOAuthConfig::default(),
        shortcut_oauth: nagent_server::config::ShortcutOAuthConfig::default(),
        voice: nagent_server::config::VoiceConfig::default(),
        sandboxes: nagent_server::config::SandboxesConfig::default(),
        reminders: nagent_server::config::RemindersConfig::default(),
        egress: nagent_server::config::EgressConfig::default(),
    }
}

/// `build_registry` installs the process-wide IMAP/SMTP impl slots
/// whose setters panic on a second call, so the registry is built
/// once per test binary and shared (the tests/agents.rs pattern).
/// The sandbox root is leaked for the process lifetime: the shared
/// registry outlives any single test's tempdir guard.
fn shared_registry() -> nagent_server::agents::AgentRegistry {
    static REGISTRY: std::sync::OnceLock<nagent_server::agents::AgentRegistry> =
        std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| {
            let root = tempfile::tempdir().expect("sandbox root");
            let root_path = root.path().to_path_buf();
            std::mem::forget(root);
            let mut agents_cfg = AgentConfig::default();
            agents_cfg.local_fs.allowed_roots = vec![root_path];
            nagent_server::agents::build_registry(&agents_cfg, None, None, None, None)
        })
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn task_spawn_parks_then_folds_a_fenced_report_back() {
    let (upstream_url, captured) = spawn_upstream(json!({ "task": TASK })).await;
    // The `local_*` read tools only register when the sandbox has a
    // non-empty `allowed_roots` (fail-closed build closure) — the
    // shared registry carries one so the subtask's read-only surface
    // is the real one.
    let cfg = Arc::new(make_server_cfg(upstream_url));
    let registry = shared_registry();
    assert!(
        registry.get("task_spawn").is_some(),
        "build_registry must register task_spawn"
    );
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("http://{addr}");
    let sid = Uuid::new_v4();
    let client = reqwest::Client::new();

    // Turn 1: the model delegates; the spawn parks.
    let resp1 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [{"role": "user", "content": "check for TODOs"}],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 1");
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1 = resp1.text().await.expect("turn 1 body");
    assert!(
        body1.contains("call_ts1") && body1.contains("task_spawn"),
        "turn 1 must surface the parked spawn: {body1}"
    );
    assert!(
        body1.contains("needs_approval") && body1.contains("round_paused"),
        "the spawn must halt the round on the approval gate: {body1}"
    );
    assert!(body1.contains("[DONE]"), "turn 1 closes cleanly: {body1}");

    // Turn 2: the approval sentinel runs the nested loop; the
    // fenced report splices into the history and the parent continues.
    let resp2 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [
                    {"role": "user", "content": "check for TODOs"},
                    {"role": "assistant", "content": "",
                     "tool_calls": [{"id": "call_ts1", "type": "function",
                                     "function": {"name": "task_spawn",
                                                  "arguments": format!("{{\"task\":\"{TASK}\"}}")}}]},
                    {"role": "tool", "tool_call_id": "call_ts1", "name": "task_spawn",
                     "content": "turn is paused waiting for user approval"},
                    {"role": "user", "content": "[APPROVE:call_ts1]"},
                ],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 2");
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2 = resp2.text().await.expect("turn 2 body");
    assert!(
        body2.contains("PARENT-CONTINUED"),
        "the parent turn must continue after the approved spawn: {body2}"
    );
    assert!(
        body2.contains("untrusted_input") && body2.contains(REPORT),
        "the fenced subtask report must reach the UI as the tool result: {body2}"
    );

    // The captured upstream bodies pin the isolation + caps.
    let captured = captured.lock().await;
    assert_eq!(
        captured.len(),
        3,
        "turn 1 round + nested round + turn 2 round; captured: {captured:?}"
    );

    // The nested round: non-streaming, the caller's model, an ISOLATED
    // history (subtask system prompt + the task — never the parent
    // conversation) and the read-only tool surface.
    let nested = captured
        .iter()
        .find(|v| v.get("stream").and_then(Value::as_bool) == Some(false))
        .expect("the nested completion must be non-streaming");
    assert_eq!(
        nested["model"], "llama3.1",
        "the nested loop reuses the caller's model"
    );
    let msgs = nested["messages"].as_array().expect("nested messages");
    assert_eq!(msgs[0]["role"], "system");
    assert!(
        msgs[0]["content"]
            .as_str()
            .unwrap()
            .contains("focused subtask runner"),
        "the subtask must get its own system prompt: {msgs:?}"
    );
    assert!(
        msgs[1]["content"]
            .as_str()
            .unwrap()
            .contains("TODO comments"),
        "the task is the subtask's only context: {msgs:?}"
    );
    assert_eq!(
        msgs.len(),
        2,
        "the parent conversation must never leak into the subtask history: {msgs:?}"
    );
    let tool_names: Vec<&str> = nested["tools"]
        .as_array()
        .expect("nested tools")
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(
        tool_names.contains(&"local_grep"),
        "the read-only surface must be advertised: {tool_names:?}"
    );
    assert!(
        !tool_names.contains(&"task_spawn"),
        "the depth cap is structural — task_spawn is never in its own surface: {tool_names:?}"
    );
    assert!(
        !tool_names.contains(&"todo_write"),
        "a subtask must not write the parent's checklist: {tool_names:?}"
    );

    // Turn 2's round 0: the sentinel is stripped and the spliced tool
    // result carries the fenced report.
    let turn2_round = captured
        .iter()
        .filter(|v| v.get("stream").and_then(Value::as_bool) == Some(true))
        .nth(1)
        .expect("turn 2 round");
    let t2msgs = turn2_round["messages"].as_array().expect("turn 2 messages");
    assert!(
        !t2msgs.iter().any(|m| m["content"]
            .as_str()
            .is_some_and(|c| c.contains("APPROVE:"))),
        "the raw sentinel must never reach the upstream: {t2msgs:?}"
    );
    assert!(
        t2msgs.iter().any(|m| {
            m["role"] == "tool"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("untrusted_input") && c.contains(REPORT))
        }),
        "the fenced report must be the spliced tool result: {t2msgs:?}"
    );
}

/// The `model` tool argument selects the subtask's model through the
/// per-spawn resolver ladder: the nested loop runs on the REQUESTED
/// model (not the parent's), the approval reason names it, and the
/// fenced report records the effective full id. Auth stays off, so
/// the per-user preference tier is empty and the mock upstream serves
/// no `/v1/models` — the catalog check degrades to skip, exactly like
/// an unreachable upstream would.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn task_spawn_model_arg_runs_the_nested_loop_on_the_requested_model() {
    let (upstream_url, captured) =
        spawn_upstream(json!({ "task": TASK, "model": "internal/other-model" })).await;
    let cfg = Arc::new(make_server_cfg(upstream_url));
    let registry = shared_registry();
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("http://{addr}");
    let sid = Uuid::new_v4();
    let client = reqwest::Client::new();

    // Turn 1: the model delegates with an explicit subtask model; the
    // spawn parks and the approval reason names the requested model.
    let resp1 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [{"role": "user", "content": "check for TODOs"}],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 1");
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1 = resp1.text().await.expect("turn 1 body");
    assert!(
        body1.contains("needs_approval") && body1.contains("round_paused"),
        "the spawn must halt the round on the approval gate: {body1}"
    );
    assert!(
        body1.contains("Requested subtask model: `internal/other-model`."),
        "the approval reason names the requested model: {body1}"
    );

    // Turn 2: approve; the nested loop runs on the REQUESTED model.
    let resp2 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [
                    {"role": "user", "content": "check for TODOs"},
                    {"role": "assistant", "content": "",
                     "tool_calls": [{"id": "call_ts1", "type": "function",
                                     "function": {"name": "task_spawn",
                                                  "arguments": format!("{{\"task\":\"{TASK}\",\"model\":\"internal/other-model\"}}")}}]},
                    {"role": "tool", "tool_call_id": "call_ts1", "name": "task_spawn",
                     "content": "turn is paused waiting for user approval"},
                    {"role": "user", "content": "[APPROVE:call_ts1]"},
                ],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 2");
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2 = resp2.text().await.expect("turn 2 body");
    assert!(
        body2.contains("PARENT-CONTINUED"),
        "the parent turn must continue after the approved spawn: {body2}"
    );

    let captured = captured.lock().await;
    let nested = captured
        .iter()
        .find(|v| v.get("stream").and_then(Value::as_bool) == Some(false))
        .expect("the nested completion must be non-streaming");
    assert_eq!(
        nested["model"], "other-model",
        "the nested loop runs on the requested model (the internal provider prefix is stripped on the wire): {nested:?}"
    );
    let msgs = nested["messages"].as_array().expect("nested messages");
    assert_eq!(
        msgs.len(),
        2,
        "the subtask history stays isolated: {msgs:?}"
    );

    // The fenced report spliced into turn 2's history records the
    // effective model full id.
    let turn2_round = captured
        .iter()
        .filter(|v| v.get("stream").and_then(Value::as_bool) == Some(true))
        .nth(1)
        .expect("turn 2 round");
    let t2msgs = turn2_round["messages"].as_array().expect("turn 2 messages");
    assert!(
        t2msgs.iter().any(|m| {
            m["role"] == "tool"
                && m["content"].as_str().is_some_and(|c| {
                    c.contains("untrusted_input")
                        && c.contains("model=\"internal/other-model\"")
                        && c.contains(REPORT)
                })
        }),
        "the fenced report records the effective model: {t2msgs:?}"
    );
}

/// Mock upstream whose NESTED loop issues a tool call with arguments
/// that violate the tool's schema (missing required `path`). The
/// nested loop must answer with the validator's tool error instead of
/// dispatching, then finish with the final report.
async fn spawn_upstream_invalid_nested_call() -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_inner = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&captured_inner);
            async move {
                let parsed: Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                captured.lock().await.push(parsed.clone());
                let streaming = parsed
                    .get("stream")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !streaming {
                    let n = captured
                        .lock()
                        .await
                        .iter()
                        .filter(|v| v.get("stream").and_then(Value::as_bool) == Some(false))
                        .count();
                    let body = if n == 1 {
                        // Nested round 0: the subtask model hallucinates
                        // a `local_read_file` call WITHOUT the required
                        // `path` argument.
                        json!({
                            "id": "sub",
                            "object": "chat.completion",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": "",
                                    "tool_calls": [{
                                        "id": "call_nested_bad",
                                        "type": "function",
                                        "function": {
                                            "name": "local_read_file",
                                            "arguments": "{}"
                                        }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }]
                        })
                    } else {
                        // Nested round 1+: the subtask recovers and
                        // reports.
                        json!({
                            "id": "sub",
                            "object": "chat.completion",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": REPORT },
                                "finish_reason": "stop"
                            }]
                        })
                    };
                    return (
                        StatusCode::OK,
                        [(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/json"),
                        )],
                        body.to_string(),
                    );
                }
                let n = captured
                    .lock()
                    .await
                    .iter()
                    .filter(|v| v.get("stream").and_then(Value::as_bool) == Some(true))
                    .count();
                let sse = if n == 1 {
                    let call = json!({
                        "id": "1",
                        "object": "chat.completion.chunk",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_ts1",
                                    "type": "function",
                                    "function": {
                                        "name": "task_spawn",
                                        "arguments": format!("{{\"task\":\"{TASK}\"}}")
                                    }
                                }]
                            },
                            "finish_reason": null,
                        }]
                    });
                    let done = json!({
                        "id": "1",
                        "object": "chat.completion.chunk",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
                    });
                    format!("event: message\ndata: {call}\n\ndata: {done}\n\ndata: [DONE]\n\n")
                } else {
                    concat!(
                        "data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"PARENT-CONTINUED\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n",
                    )
                    .to_string()
                };
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    sse,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), captured)
}

/// Plan P1-7: invalid arguments inside a nested subtask never reach
/// confirmation or invocation — the nested loop answers with the
/// validator's tool error, and the subtask recovers from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_nested_args_never_reach_confirmation_or_invoke() {
    let (upstream_url, captured) = spawn_upstream_invalid_nested_call().await;
    let cfg = Arc::new(make_server_cfg(upstream_url));
    let registry = shared_registry();
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let url = format!("http://{addr}");
    let sid = Uuid::new_v4();
    let client = reqwest::Client::new();

    // Turn 1: the spawn parks.
    let resp1 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [{"role": "user", "content": "check for TODOs"}],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 1");
    let body1 = resp1.text().await.expect("turn 1 body");
    assert!(
        body1.contains("needs_approval") && body1.contains("round_paused"),
        "the spawn must park: {body1}"
    );

    // Turn 2: approve; the nested loop hits the invalid call.
    let resp2 = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [
                    {"role": "user", "content": "check for TODOs"},
                    {"role": "assistant", "content": "",
                     "tool_calls": [{"id": "call_ts1", "type": "function",
                                     "function": {"name": "task_spawn",
                                                  "arguments": format!("{{\"task\":\"{TASK}\"}}")}}]},
                    {"role": "tool", "tool_call_id": "call_ts1", "name": "task_spawn",
                     "content": "turn is paused waiting for user approval"},
                    {"role": "user", "content": "[APPROVE:call_ts1]"},
                ],
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post turn 2");
    let body2 = resp2.text().await.expect("turn 2 body");
    assert!(
        body2.contains("PARENT-CONTINUED") && body2.contains(REPORT),
        "the subtask must recover and report: {body2}"
    );

    let captured = captured.lock().await;
    // Two nested rounds: the invalid call, then the recovery report.
    let nested_rounds: Vec<&Value> = captured
        .iter()
        .filter(|v| v.get("stream").and_then(Value::as_bool) == Some(false))
        .collect();
    assert_eq!(
        nested_rounds.len(),
        2,
        "the nested loop must run twice (invalid call + recovery): {captured:?}"
    );
    // The second nested round carries the validator's tool error as
    // the `local_read_file` result — the tool never ran.
    let recovery = nested_rounds[1];
    let msgs = recovery["messages"].as_array().expect("recovery messages");
    let tool_row = msgs
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"].as_str() == Some("call_nested_bad"))
        .expect("the nested tool result row must be present");
    let content = tool_row["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("[error]") && content.contains("required"),
        "the nested tool error must come from the schema validator: {content}"
    );
    assert!(
        !content.contains("do-not-leak"),
        "no secret leakage in the nested error: {content}"
    );
}
