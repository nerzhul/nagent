//! Integration tests — central tool-argument schema validation
//! (plan P1-7): every production dispatch path validates a tool
//! call's arguments against the agent's `parameters_schema()` before
//! confirmation, approval creation or `invoke`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::post;
use nagent_agents::agents::{Agent, AgentError, AgentRegistry, ConfirmationDecision, UserContext};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

use nagent_server::AppState;
use nagent_server::config::{
    AgentConfig, LlmAuthMode, LlmConfig, LlmProvider, RateLimitConfig, TrustedProxiesConfig,
};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::testing::app_state;

/// A stub agent whose schema is fixed at construction and whose
/// `requires_confirmation` / `invoke` calls are counted so the tests
/// can prove the gate order (validate → confirm → dispatch).
struct CountingStub {
    name: &'static str,
    schema: Value,
    gated: bool,
    confirm_count: Arc<AtomicUsize>,
    invoke_count: Arc<AtomicUsize>,
    /// When set, `invoke` echoes the received arguments as JSON so
    /// the test can prove the validator does not mutate them.
    echo: bool,
}

#[async_trait]
impl Agent for CountingStub {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "stub: argument-validation regression guard"
    }
    fn parameters_schema(&self) -> Value {
        self.schema.clone()
    }
    async fn invoke(&self, _ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        self.invoke_count.fetch_add(1, Ordering::SeqCst);
        if self.echo {
            Ok(args.to_string())
        } else {
            Ok(r#"{"ok":true}"#.into())
        }
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        if self.gated {
            self.confirm_count.fetch_add(1, Ordering::SeqCst);
            ConfirmationDecision::NeedsConfirmation {
                reason: format!("{}: always requires confirmation", self.name),
            }
        } else {
            ConfirmationDecision::Allow
        }
    }
}

/// A gated stub whose schema can be mutated between the park and the
/// approve turn — drives the approval-replay revalidation test. The
/// schema lives behind an `Arc<Mutex<…>>` so the test can drift it
/// after the registry took its own clone.
struct DriftStub {
    schema: Arc<std::sync::Mutex<Value>>,
    confirm_count: Arc<AtomicUsize>,
    invoke_count: Arc<AtomicUsize>,
}

#[async_trait]
impl Agent for DriftStub {
    fn name(&self) -> &str {
        "stub_drift"
    }
    fn description(&self) -> &str {
        "stub: schema drift between park and approve"
    }
    fn parameters_schema(&self) -> Value {
        self.schema.lock().unwrap().clone()
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        self.invoke_count.fetch_add(1, Ordering::SeqCst);
        Ok(r#"{"ok":true}"#.into())
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        self.confirm_count.fetch_add(1, Ordering::SeqCst);
        ConfirmationDecision::NeedsConfirmation {
            reason: "stub_drift: always requires confirmation".into(),
        }
    }
}

fn make_server_cfg(upstream_url: String, debug_log_path: Option<String>) -> nagent_server::Config {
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
            tool_debug_log_path: debug_log_path,
            tool_debug_max_field_bytes: 4096,
            context_usage_in_ui: true,
            auto_compact: true,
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

/// One scripted upstream round: the tool calls the fake LLM emits.
type ScriptedCall = (String, String, String); // (call id, tool name, raw arguments)

/// Spawn a fake upstream that emits `rounds[0]` on the first request,
/// `rounds[1]` on the second, and a plain-text final answer for every
/// later request. Every request body is captured for assertions.
async fn spawn_upstream(
    rounds: Vec<Vec<ScriptedCall>>,
) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<Value>>>) {
    let request_count = Arc::new(AtomicUsize::new(0));
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let rounds = Arc::new(rounds);
    let count_inner = Arc::clone(&request_count);
    let rounds_inner = Arc::clone(&rounds);
    let captured_inner = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let count = Arc::clone(&count_inner);
            let rounds = Arc::clone(&rounds_inner);
            let captured = Arc::clone(&captured_inner);
            async move {
                let parsed: Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                captured.lock().await.push(parsed);
                let round = count.fetch_add(1, Ordering::SeqCst);
                let calls = rounds.get(round).cloned().unwrap_or_default();
                let mut body = String::new();
                if calls.is_empty() {
                    // Final answer round.
                    body.push_str("event: message\n");
                    body.push_str("data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Done.\"},\"finish_reason\":null}]}\n\n");
                    body.push_str("event: message\n");
                    body.push_str("data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
                } else {
                    for (idx, (id, name, args)) in calls.iter().enumerate() {
                        body.push_str("event: message\n");
                        let delta = json!({
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "tool_calls": [{
                                    "index": idx,
                                    "id": id,
                                    "type": "function",
                                    "function": { "name": name, "arguments": args },
                                }],
                            },
                            "finish_reason": null,
                        });
                        body.push_str(&format!("data: {{\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{}]}}\n\n", delta));
                    }
                    body.push_str("event: message\n");
                    body.push_str("data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n");
                }
                body.push_str("data: [DONE]\n\n");
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    body,
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), request_count, captured)
}

async fn start_test_server(state: Arc<AppState>) -> String {
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// Boot a server with the given registry + upstream script. Returns
/// the base URL, the state (so tests can peek at the
/// `PermissionStore`) and the captured upstream request bodies.
async fn boot(
    registry: AgentRegistry,
    rounds: Vec<Vec<ScriptedCall>>,
    debug_log_path: Option<String>,
) -> (String, Arc<AppState>, Arc<Mutex<Vec<Value>>>) {
    let (upstream_url, _requests, captured) = spawn_upstream(rounds).await;
    let cfg = Arc::new(make_server_cfg(upstream_url, debug_log_path));
    let llm_client =
        LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new should succeed");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state.clone()).await;
    (url, state, captured)
}

async fn chat(url: &str, session_id: Option<Uuid>, body: Value) -> String {
    let mut req = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(sid) = session_id {
        req = req.header("x-chat-session-id", sid.to_string());
    }
    let resp = req.body(body.to_string()).send().await.expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.text().await.expect("body")
}

fn user_body(content: &str) -> Value {
    json!({
        "messages": [{"role": "user", "content": content}],
        "stream": true,
        "model": "llama3.1",
    })
}

/// Extract the proxy-emitted `tool_result` frames in stream order.
fn tool_result_frames(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter(|f| f.starts_with("event: tool_result"))
        .filter_map(|f| {
            let data = f.split_once("\ndata: ")?.1;
            serde_json::from_str::<Value>(data).ok()
        })
        .collect()
}

fn strict_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "count": { "type": "integer", "minimum": 1, "maximum": 10 },
        },
        "required": ["name"],
        "additionalProperties": false,
    })
}

fn counting_registry() -> (AgentRegistry, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let confirm_count = Arc::new(AtomicUsize::new(0));
    let invoke_count = Arc::new(AtomicUsize::new(0));
    let mut registry = AgentRegistry::empty();
    registry.push_agent(CountingStub {
        name: "stub_strict",
        schema: strict_schema(),
        gated: false,
        confirm_count: confirm_count.clone(),
        invoke_count: invoke_count.clone(),
        echo: true,
    });
    (registry, confirm_count, invoke_count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_json_becomes_a_tool_error_never_null() {
    let rounds = vec![vec![(
        "call_bad".to_string(),
        "stub_strict".to_string(),
        "{not valid json".to_string(), // malformed
    )]];
    let (registry, _c, invoke_count) = counting_registry();
    let (url, _state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, None, user_body("go")).await;

    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 1, "one tool_result frame: {body}");
    assert_eq!(frames[0]["ok"], json!(false));
    assert!(
        frames[0]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("not valid JSON"),
        "fixed refusal message expected: {}",
        frames[0]["content"]
    );
    assert_eq!(
        invoke_count.load(Ordering::SeqCst),
        0,
        "malformed JSON must never dispatch"
    );
    assert!(
        !body.contains("needs_approval") && !body.contains("event: round_paused"),
        "no approval flow on a malformed call: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn schema_violations_are_rejected_before_confirmation_and_invoke() {
    let cases: Vec<(Value, &str)> = vec![
        (json!({ "count": 3 }), "required"), // required `name` absent
        (json!({ "name": 5 }), "type"),      // string expected, integer given
        (json!({ "name": "a", "extra": 1 }), "additionalProperties"),
        (json!({ "name": "a", "count": 99 }), "maximum"),
    ];
    for (args, expected_keyword) in cases {
        let rounds = vec![vec![(
            "call_x".to_string(),
            "stub_strict".to_string(),
            args.to_string(),
        )]];
        let (registry, confirm_count, invoke_count) = counting_registry();
        let (url, _state, _captured) = boot(registry, rounds, None).await;
        let body = chat(&url, None, user_body("go")).await;

        let frames = tool_result_frames(&body);
        assert_eq!(frames.len(), 1, "case {expected_keyword}: {body}");
        assert_eq!(frames[0]["ok"], json!(false), "case {expected_keyword}");
        let content = frames[0]["content"].as_str().unwrap_or_default();
        assert!(
            content.contains(expected_keyword),
            "case {expected_keyword}: error must name the failed keyword, got: {content}"
        );
        assert_eq!(
            confirm_count.load(Ordering::SeqCst),
            0,
            "case {expected_keyword}: requires_confirmation must not run"
        );
        assert_eq!(
            invoke_count.load(Ordering::SeqCst),
            0,
            "case {expected_keyword}: invoke must not run"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undeclared_key_is_rejected_without_leaking_its_name() {
    let rounds = vec![vec![(
        "call_leak".to_string(),
        "stub_strict".to_string(),
        r#"{"name":"ok","password":"do-not-leak"}"#.to_string(),
    )]];
    let (registry, _c, invoke_count) = counting_registry();
    let (url, _state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, None, user_body("go")).await;
    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["ok"], json!(false));
    // The tool RESULT (what the model reads back) must not carry the
    // model-supplied key name or value. The live `tool_call` frame
    // still echoes the raw arguments to the browser — pre-existing
    // behavior outside this plan's scope.
    let content = frames[0]["content"].as_str().unwrap_or_default();
    assert!(
        !content.contains("do-not-leak"),
        "the secret value must never appear in the tool error: {content}"
    );
    assert!(
        !content.contains("password"),
        "the model-supplied key name must never appear in the tool error: {content}"
    );
    assert_eq!(invoke_count.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nested_invalid_argument_reports_the_safe_path() {
    let schema = json!({
        "type": "object",
        "properties": {
            "inner": {
                "type": "object",
                "properties": { "x": { "type": "integer" } },
                "required": ["x"],
            },
        },
        "required": ["inner"],
        "additionalProperties": false,
    });
    let mut registry = AgentRegistry::empty();
    let invoke_count = Arc::new(AtomicUsize::new(0));
    registry.push_agent(CountingStub {
        name: "stub_nested",
        schema,
        gated: false,
        confirm_count: Arc::new(AtomicUsize::new(0)),
        invoke_count: invoke_count.clone(),
        echo: false,
    });
    let rounds = vec![vec![(
        "call_nested".to_string(),
        "stub_nested".to_string(),
        r#"{"inner": {}}"#.to_string(),
    )]];
    let (url, _state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, None, user_body("go")).await;
    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 1);
    let content = frames[0]["content"].as_str().unwrap_or_default();
    assert!(
        content.contains("/inner"),
        "the error must carry the safe instance path: {content}"
    );
    assert_eq!(invoke_count.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn valid_args_reach_invoke_unchanged() {
    let args = json!({ "name": "paris", "count": 3 });
    let rounds = vec![vec![(
        "call_ok".to_string(),
        "stub_strict".to_string(),
        args.to_string(),
    )]];
    let (registry, _c, invoke_count) = counting_registry();
    let (url, _state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, None, user_body("go")).await;

    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 1, "{body}");
    assert_eq!(frames[0]["ok"], json!(true), "{body}");
    // The echo stub returns the received arguments verbatim.
    let echoed: Value =
        serde_json::from_str(frames[0]["content"].as_str().unwrap()).expect("echo payload is JSON");
    assert_eq!(echoed, args, "invoke must receive the arguments unchanged");
    assert_eq!(invoke_count.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_gated_call_produces_no_approval_and_no_pending_row() {
    let mut registry = AgentRegistry::empty();
    let confirm_count = Arc::new(AtomicUsize::new(0));
    let invoke_count = Arc::new(AtomicUsize::new(0));
    registry.push_agent(CountingStub {
        name: "stub_gated",
        schema: strict_schema(),
        gated: true,
        confirm_count: confirm_count.clone(),
        invoke_count: invoke_count.clone(),
        echo: false,
    });
    let sid = Uuid::new_v4();
    // Invalid: missing required `name`.
    let rounds = vec![vec![(
        "call_gated_bad".to_string(),
        "stub_gated".to_string(),
        json!({ "count": 2 }).to_string(),
    )]];
    let (url, state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, Some(sid), user_body("go")).await;

    assert!(
        !body.contains("needs_approval"),
        "an invalid gated call must not raise an approval card: {body}"
    );
    assert!(
        !body.contains("event: round_paused"),
        "an invalid gated call must not pause the round: {body}"
    );
    assert_eq!(
        confirm_count.load(Ordering::SeqCst),
        0,
        "validation runs before requires_confirmation"
    );
    assert_eq!(invoke_count.load(Ordering::SeqCst), 0);
    assert!(
        state
            .permission_store
            .take_pending(sid, "call_gated_bad")
            .is_none(),
        "no pending-approval row may be created for an invalid call"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn valid_gated_call_still_parks_normally() {
    let mut registry = AgentRegistry::empty();
    let confirm_count = Arc::new(AtomicUsize::new(0));
    let invoke_count = Arc::new(AtomicUsize::new(0));
    registry.push_agent(CountingStub {
        name: "stub_gated",
        schema: strict_schema(),
        gated: true,
        confirm_count: confirm_count.clone(),
        invoke_count: invoke_count.clone(),
        echo: false,
    });
    let sid = Uuid::new_v4();
    let rounds = vec![vec![(
        "call_gated_ok".to_string(),
        "stub_gated".to_string(),
        json!({ "name": "paris" }).to_string(),
    )]];
    let (url, state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, Some(sid), user_body("go")).await;

    assert!(
        body.contains("\"needs_approval\":true"),
        "a valid gated call must still park: {body}"
    );
    assert_eq!(body.matches("event: round_paused").count(), 1);
    assert_eq!(confirm_count.load(Ordering::SeqCst), 1);
    assert_eq!(invoke_count.load(Ordering::SeqCst), 0);
    assert!(
        state
            .permission_store
            .take_pending(sid, "call_gated_ok")
            .is_some(),
        "the pending row must exist for a valid gated call"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_valid_invalid_calls_preserve_result_order() {
    let rounds = vec![vec![
        (
            "call_bad".to_string(),
            "stub_strict".to_string(),
            json!({ "count": "nope" }).to_string(), // invalid: type
        ),
        (
            "call_ok".to_string(),
            "stub_strict".to_string(),
            json!({ "name": "paris" }).to_string(), // valid
        ),
    ]];
    let (registry, _c, invoke_count) = counting_registry();
    let (url, _state, _captured) = boot(registry, rounds, None).await;
    let body = chat(&url, None, user_body("go")).await;

    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 2, "{body}");
    // Original call order: the invalid call first.
    assert_eq!(frames[0]["id"], json!("call_bad"));
    assert_eq!(frames[0]["ok"], json!(false));
    assert_eq!(
        frames[0]["duration_ms"],
        json!(null),
        "an invalid call carries no dispatch duration"
    );
    assert_eq!(frames[1]["id"], json!("call_ok"));
    assert_eq!(frames[1]["ok"], json!(true));
    assert_eq!(
        invoke_count.load(Ordering::SeqCst),
        1,
        "only the valid call dispatched"
    );
    // The `dropped` marker stays reserved for siblings dropped by an
    // earlier gate — an invalid call is a plain tool error.
    assert!(
        !body.contains("dropped"),
        "decision=null, not decision=\"dropped\": {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approval_replay_rejects_drifted_invalid_arguments() {
    // v1: permissive — `{"note": "hi"}` parks fine.
    let schema = Arc::new(std::sync::Mutex::new(json!({
        "type": "object",
        "properties": { "note": { "type": "string" } },
    })));
    let invoke_count = Arc::new(AtomicUsize::new(0));
    let mut registry = AgentRegistry::empty();
    registry.push_agent(DriftStub {
        schema: Arc::clone(&schema),
        confirm_count: Arc::new(AtomicUsize::new(0)),
        invoke_count: Arc::clone(&invoke_count),
    });

    let sid = Uuid::new_v4();
    let rounds = vec![vec![(
        "call_drift".to_string(),
        "stub_drift".to_string(),
        json!({ "note": "hi" }).to_string(),
    )]];
    let (url, _state, captured) = boot(registry, rounds, None).await;
    let body1 = chat(&url, Some(sid), user_body("do it")).await;
    assert!(
        body1.contains("\"needs_approval\":true"),
        "turn 1 must park: {body1}"
    );

    // Schema drift between park and approve: v2 now requires `token`.
    *schema.lock().unwrap() = json!({
        "type": "object",
        "properties": { "note": { "type": "string" }, "token": { "type": "string" } },
        "required": ["token"],
    });

    // Approve turn: the parked args `{"note": "hi"}` no longer satisfy
    // the schema — the replay must fail as a tool error, never invoke.
    let turn2 = json!({
        "messages": [
            {"role": "user", "content": "do it"},
            {"role": "assistant", "content": "",
             "tool_calls": [{"id": "call_drift", "type": "function",
                             "function": {"name": "stub_drift", "arguments": "{\"note\":\"hi\"}"}}]},
            {"role": "tool", "tool_call_id": "call_drift", "name": "stub_drift",
             "content": "turn is paused waiting for user approval"},
            {"role": "user", "content": "[APPROVE:call_drift]"}
        ],
        "stream": true,
        "model": "llama3.1",
    });
    let body2 = chat(&url, Some(sid), turn2).await;
    assert!(
        !body2.contains("needs_approval"),
        "the failed replay must not raise a second approval: {body2}"
    );
    assert_eq!(
        invoke_count.load(Ordering::SeqCst),
        0,
        "a drifted parked call must never invoke"
    );

    // The intercept splices the validation error into the history it
    // forwards upstream (same pattern as the expired / unknown-agent
    // error paths — no wire frame, the tool row carries the error).
    let requests = captured.lock().await;
    assert!(requests.len() >= 2, "both turns must reach upstream");
    let approve_turn = requests.last().unwrap();
    let tool_rows: Vec<&Value> = approve_turn
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| {
            msgs.iter()
                .filter(|m| {
                    m.get("role").and_then(|r| r.as_str()) == Some("tool")
                        && m.get("tool_call_id").and_then(|i| i.as_str()) == Some("call_drift")
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(tool_rows.len(), 1, "exactly one spliced tool row");
    let content = tool_rows[0]
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    assert!(
        content.contains("[error]") && (content.contains("required") || content.contains("token")),
        "the spliced tool row must carry the validation error: {content}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn debug_log_invalid_args_event_excludes_secrets() {
    let dir = std::env::temp_dir().join(format!("nagent_p17_debug_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("debug.jsonl");
    let log_str = log_path.to_string_lossy().into_owned();

    let rounds = vec![vec![(
        "call_secret".to_string(),
        "stub_strict".to_string(),
        r#"{"name":"paris","token":"super-secret-value"}"#.to_string(),
    )]];
    let (registry, _c, _i) = counting_registry();
    let (url, _state, _captured) = boot(registry, rounds, Some(log_str.clone())).await;
    let body = chat(&url, None, user_body("go")).await;
    // The invalid call is rejected (undeclared `token` key).
    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["ok"], json!(false));

    // Give the debug sink a moment to flush, then inspect the file.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let contents = std::fs::read_to_string(&log_path).expect("debug log written");
    let events: Vec<Value> = contents
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();

    // The plan P1-7 event: call id + tool name + safe summary only.
    let invalid = events
        .iter()
        .find(|e| e["event"] == "invalid_args")
        .expect("the invalid_args event must be logged");
    assert_eq!(invalid["id"], json!("call_secret"));
    assert_eq!(invalid["name"], json!("stub_strict"));
    let summary = invalid["summary"].as_str().unwrap_or_default();
    assert!(
        !summary.contains("super-secret-value"),
        "the safe summary must not carry raw values: {summary}"
    );
    assert!(
        !summary.contains("token"),
        "the model-supplied key name must not appear in the summary: {summary}"
    );

    // The pre-existing dispatch event stays redacted: sensitive keys
    // are replaced with `<redacted>` recursively.
    let dispatch = events
        .iter()
        .find(|e| e["event"] == "tool_dispatch")
        .expect("the tool_dispatch event must be logged");
    assert_eq!(
        dispatch["arguments"]["token"],
        json!(nagent_server::llm::debug_log::REDACTED),
        "the secret key must stay redacted in the dispatch event: {dispatch}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn verify_hook_guard_rejects_a_drifted_local_exec_shape() {
    // Contract test for the post-write verify hook's guard: the hook
    // validates its constructed `{"argv": [...]}` against the
    // `local_exec` schema before invoking, so a drifted schema (argv
    // capped at 1 element here) fails the guard closed instead of
    // dispatching.
    let drifted_local_exec = json!({
        "type": "object",
        "properties": {
            "argv": { "type": "array", "items": { "type": "string" }, "maxItems": 1 },
        },
        "required": ["argv"],
        "additionalProperties": false,
    });
    let agent = CountingStub {
        name: "local_exec",
        schema: drifted_local_exec,
        gated: false,
        confirm_count: Arc::new(AtomicUsize::new(0)),
        invoke_count: Arc::new(AtomicUsize::new(0)),
        echo: false,
    };
    let two_token_argv = json!({ "argv": ["cargo", "test"] });
    let err = nagent_agents::validate_agent_args(&agent, &two_token_argv)
        .expect_err("a drifted schema must reject the constructed args");
    assert!(matches!(err, AgentError::InvalidArguments(_)), "{err:?}");
    // The valid shape still passes — no regression for real configs.
    let one_token = json!({ "argv": ["cargo"] });
    assert!(nagent_agents::validate_agent_args(&agent, &one_token).is_ok());
}
