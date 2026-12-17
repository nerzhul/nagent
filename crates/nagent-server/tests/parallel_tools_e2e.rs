//! Integration tests for consolidated plan §1.3 P1-1 — independent
//! sibling tool calls in one round dispatch CONCURRENTLY, while the
//! permission ladder stays sequential.
//!
//! ## Coverage
//!
//! 1. **Concurrency + order parity**: a round emitting two ungated
//!    tool calls runs them in parallel (a shared tracker observes both
//!    in flight at once) — and the upstream's next round still sees the
//!    `tool` results in the model's original `tool_calls` order, even
//!    when the second call finishes first.
//! 2. **Sibling before a gate**: the calls before the first gated call
//!    run (their results stream first); the round then parks on the
//!    gate exactly as the pre-P1-1 sequential loop did.
//! 3. **Gate first**: a gated call at index 0 drops every later
//!    sibling (N5) — none is dispatched, the dropped list rides the
//!    approval card.
//! 4. **Panic isolation**: a panicking agent degrades to a tool error
//!    through the task boundary — the round continues with the other
//!    result and reaches its final answer instead of aborting the
//!    stream (the pre-P1-1 sequential loop would have taken the whole
//!    stream down).

use std::sync::{Arc, atomic::AtomicUsize};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::post;
use nagent_agents::agents::{Agent, AgentError, AgentRegistry, ConfirmationDecision, UserContext};
use nagent_agents::egress::EgressPool;
use nagent_agents::{AgentConfigs, ServiceRegistry};
use nagent_server::AppState;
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

/// Shared in-flight counter: proves two dispatches overlapped.
#[derive(Default)]
struct Concurrency {
    current: AtomicUsize,
    max: AtomicUsize,
}

impl Concurrency {
    fn enter(&self) {
        let cur = self
            .current
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.max.fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
    }
    fn exit(&self) {
        self.current
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn max(&self) -> usize {
        self.max.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Ungated stub that sleeps inside `invoke` — the sleep is the proof
/// surface: two of them in one round only overlap if the loop
/// dispatches them concurrently.
struct SleepyStub {
    name: &'static str,
    sleep: Duration,
    tracker: Arc<Concurrency>,
    invoked: Arc<AtomicUsize>,
}

#[async_trait]
impl Agent for SleepyStub {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "stub: sleeps to observe concurrent dispatch"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        self.invoked
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.tracker.enter();
        tokio::time::sleep(self.sleep).await;
        self.tracker.exit();
        Ok(format!("{}-done", self.name))
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }
}

/// Always-gated stub (same posture as `round_halts.rs`).
struct GatedStub;

#[async_trait]
impl Agent for GatedStub {
    fn name(&self) -> &str {
        "stub_gated"
    }
    fn description(&self) -> &str {
        "stub: always gated"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Err(AgentError::AgentFailed(
            "GatedStubAgent::invoke must not run on a parked round".to_string(),
        ))
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "stub_gated: always requires confirmation".into(),
        }
    }
}

/// Panics inside `invoke` — the task boundary must turn the panic into
/// a tool error instead of aborting the stream.
struct PanickyStub;

#[async_trait]
impl Agent for PanickyStub {
    fn name(&self) -> &str {
        "stub_panicky"
    }
    fn description(&self) -> &str {
        "stub: panics (JoinError isolation guard)"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        panic!("stub_panicky: intentional panic (parallel-dispatch isolation guard)");
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        // The trait default is default-deny; this stub must reach
        // `invoke` (and panic there) to exercise the task boundary.
        ConfirmationDecision::Allow
    }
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
            auto_compact: true,
            auto_compact_threshold_pct: 95,
            compact_summary_max_tokens: 2048,
            model_context_lengths: std::collections::BTreeMap::new(),
            context_keep_last_messages: 8,
            max_context_retries: 2,
            max_compactions_per_turn: 3,
            tool_prompt_summarize: true,
            tool_prompt_max_chars: 8000,
            context_warn_pct: 80,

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
        allowed_origins: nagent_server::config::AllowedOriginsConfig::default(),
        x_oauth: nagent_server::config::XOAuthConfig::default(),
        shortcut_oauth: nagent_server::config::ShortcutOAuthConfig::default(),
        voice: nagent_server::config::VoiceConfig::default(),
        sandboxes: nagent_server::config::SandboxesConfig::default(),
        reminders: nagent_server::config::RemindersConfig::default(),
    }
}

/// Mock upstream: round 0 emits one `tool_calls` chunk per entry of
/// `round0` (`(call_id, tool_name)`), every later round answers with
/// `final_text` + `finish_reason: "stop"`. Records every request body.
async fn spawn_upstream(
    round0: Vec<(&'static str, &'static str)>,
    final_text: &'static str,
) -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_inner = Arc::clone(&captured);
    let calls = Arc::clone(&captured_inner);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&calls);
            let round0 = round0.clone();
            let final_text = final_text.to_string();
            async move {
                let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
                captured.lock().await.push(parsed);
                let n = {
                    let cap = captured.lock().await;
                    cap.len() - 1
                };
                let sse = if n == 0 {
                    let mut out = String::new();
                    for (i, (call_id, tool)) in round0.iter().enumerate() {
                        let chunk = json!({
                            "id": "r0",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": i,
                                        "id": call_id,
                                        "type": "function",
                                        "function": {"name": tool, "arguments": "{}"},
                                    }]
                                },
                                "finish_reason": null,
                            }],
                        });
                        out.push_str(&format!("data: {chunk}\n\n"));
                    }
                    out.push_str(
                        "data: {\"id\":\"r0\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                         data: [DONE]\n\n",
                    );
                    out
                } else {
                    format!(
                        "data: {{\"id\":\"r1\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{final_text:?}}},\"finish_reason\":null}}]}}\n\n\
                         data: {{\"id\":\"r1\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: [DONE]\n\n"
                    )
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

async fn start_test_server(state: Arc<AppState>) -> String {
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn post_turn(url: &str, messages: Value) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            json!({
                "messages": messages,
                "stream": true,
                "model": "llama3.1",
            })
            .to_string(),
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.text().await.expect("body")
}

/// The `event: tool_result` frames of a stream body, in wire order.
fn tool_result_frames(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter(|f| f.starts_with("event: tool_result"))
        .map(String::from)
        .collect()
}

/// The proxy-emitted `event: tool_call` frames (the ones carrying
/// `"args":` — the upstream's own deltas use `function.arguments`).
fn proxy_tool_call_frames(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter(|f| f.starts_with("event: tool_call") && f.contains("\"args\":"))
        .map(String::from)
        .collect()
}

/// The `tool_call_id`s of the `role: "tool"` messages of one captured
/// request body, in wire order.
fn tool_message_ids(body: &Value) -> Vec<String> {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|msgs| {
            msgs.iter()
                .filter(|m| m.get("role").and_then(Value::as_str) == Some("tool"))
                .filter_map(|m| {
                    m.get("tool_call_id")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_siblings_dispatch_concurrently_and_keep_order() {
    let tracker = Arc::new(Concurrency::default());
    let invoked_a = Arc::new(AtomicUsize::new(0));
    let invoked_b = Arc::new(AtomicUsize::new(0));
    // `sleepy_b` finishes FIRST — the upstream order assertion below
    // is the order-parity guard: results must still surface in the
    // model's original `tool_calls` order.
    let (upstream, captured) = spawn_upstream(
        vec![("call_a", "sleepy_a"), ("call_b", "sleepy_b")],
        "both done",
    )
    .await;

    let cfg = Arc::new(make_server_cfg(upstream));
    let mut registry =
        AgentRegistry::from_config(&AgentConfigs::default(), true, &EgressPool::new());
    registry.push_agent(SleepyStub {
        name: "sleepy_a",
        sleep: Duration::from_millis(300),
        tracker: Arc::clone(&tracker),
        invoked: Arc::clone(&invoked_a),
    });
    registry.push_agent(SleepyStub {
        name: "sleepy_b",
        sleep: Duration::from_millis(80),
        tracker: Arc::clone(&tracker),
        invoked: Arc::clone(&invoked_b),
    });
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;

    let body = post_turn(&url, json!([{ "role": "user", "content": "run both" }])).await;

    // Concurrency: both dispatches overlapped in flight.
    assert!(
        tracker.max() >= 2,
        "the two independent calls must run concurrently; max observed = {}",
        tracker.max()
    );
    assert_eq!(invoked_a.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(invoked_b.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Both results streamed, in the model's original call order
    // (call_a first even though sleepy_b finished first).
    let frames = tool_result_frames(&body);
    assert_eq!(frames.len(), 2, "both results must stream: {body}");
    let pos_a = frames
        .iter()
        .position(|f| f.contains("call_a"))
        .expect("call_a result frame");
    let pos_b = frames
        .iter()
        .position(|f| f.contains("call_b"))
        .expect("call_b result frame");
    assert!(
        pos_a < pos_b,
        "results must keep the original tool_calls order: {frames:?}"
    );
    assert!(frames[pos_a].contains("\"ok\":true") && frames[pos_a].contains("sleepy_a-done"));
    assert!(frames[pos_b].contains("\"ok\":true") && frames[pos_b].contains("sleepy_b-done"));

    // The continuation round sees the tool messages in the original
    // order — the upstream contract is unchanged.
    let calls = captured.lock().await;
    assert_eq!(calls.len(), 2, "round 0 + the continuation: {calls:?}");
    assert_eq!(
        tool_message_ids(&calls[1]),
        vec!["call_a".to_string(), "call_b".to_string()],
        "the continuation round's tool messages must follow the original order"
    );

    assert!(
        body.contains("both done"),
        "the final answer must stream: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sibling_before_gate_runs_then_round_parks() {
    let tracker = Arc::new(Concurrency::default());
    let invoked_fast = Arc::new(AtomicUsize::new(0));
    let (upstream, captured) = spawn_upstream(
        vec![("call_fast", "sleepy_fast"), ("call_gated", "stub_gated")],
        "unused",
    )
    .await;

    let cfg = Arc::new(make_server_cfg(upstream));
    let mut registry =
        AgentRegistry::from_config(&AgentConfigs::default(), true, &EgressPool::new());
    registry.push_agent(SleepyStub {
        name: "sleepy_fast",
        sleep: Duration::from_millis(20),
        tracker: Arc::clone(&tracker),
        invoked: Arc::clone(&invoked_fast),
    });
    registry.push_agent(GatedStub);
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;

    let body = post_turn(&url, json!([{ "role": "user", "content": "do it" }])).await;

    // The ungated sibling ran…
    assert_eq!(invoked_fast.load(std::sync::atomic::Ordering::SeqCst), 1);
    // …its result streamed BEFORE the approval card…
    let ok_pos = body
        .find("event: tool_result")
        .expect("a tool_result frame");
    let approval_pos = body
        .find("\"needs_approval\":true")
        .expect("the approval card");
    assert!(
        ok_pos < approval_pos,
        "the pre-gate sibling's result must precede the approval card: {body}"
    );
    // …the gated call never ran…
    assert!(body.contains("call_gated") && body.contains("stub_gated"));
    // …and the round parked.
    assert_eq!(body.matches("event: round_paused").count(), 1, "{body}");
    let calls = captured.lock().await;
    assert_eq!(
        calls.len(),
        1,
        "a parked round gets no continuation: {calls:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_first_drops_later_sibling() {
    let tracker = Arc::new(Concurrency::default());
    let invoked_fast = Arc::new(AtomicUsize::new(0));
    let (upstream, _captured) = spawn_upstream(
        vec![("call_gated", "stub_gated"), ("call_fast", "sleepy_fast")],
        "unused",
    )
    .await;

    let cfg = Arc::new(make_server_cfg(upstream));
    let mut registry =
        AgentRegistry::from_config(&AgentConfigs::default(), true, &EgressPool::new());
    registry.push_agent(GatedStub);
    registry.push_agent(SleepyStub {
        name: "sleepy_fast",
        sleep: Duration::from_millis(20),
        tracker,
        invoked: Arc::clone(&invoked_fast),
    });
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;

    let body = post_turn(&url, json!([{ "role": "user", "content": "do it" }])).await;

    // N5 parity with `round_halts.rs` on the new dispatch path: the
    // later sibling is never dispatched and rides the approval card's
    // dropped list.
    assert_eq!(
        invoked_fast.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the sibling after the gate must never run"
    );
    assert_eq!(
        proxy_tool_call_frames(&body).len(),
        1,
        "only the gated call gets a tool_call frame: {body}"
    );
    let needs_approval = body
        .split("\n\n")
        .find(|f| f.contains("\"needs_approval\":true"))
        .expect("needs_approval frame");
    assert!(
        needs_approval.contains("\"dropped\":[")
            && needs_approval.contains("call_fast")
            && needs_approval.contains("sleepy_fast"),
        "the approval card must carry the dropped sibling: {needs_approval}"
    );
    assert_eq!(body.matches("event: round_paused").count(), 1, "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn panicking_sibling_degrades_to_tool_error() {
    let tracker = Arc::new(Concurrency::default());
    let invoked_ok = Arc::new(AtomicUsize::new(0));
    let (upstream, captured) = spawn_upstream(
        vec![("call_panic", "stub_panicky"), ("call_ok", "sleepy_ok")],
        "recovered",
    )
    .await;

    let cfg = Arc::new(make_server_cfg(upstream));
    let mut registry =
        AgentRegistry::from_config(&AgentConfigs::default(), true, &EgressPool::new());
    registry.push_agent(PanickyStub);
    registry.push_agent(SleepyStub {
        name: "sleepy_ok",
        sleep: Duration::from_millis(20),
        tracker,
        invoked: Arc::clone(&invoked_ok),
    });
    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;

    let body = post_turn(&url, json!([{ "role": "user", "content": "do it" }])).await;

    // The panic degraded to a tool error on its own call…
    let frames = tool_result_frames(&body);
    let panic_frame = frames
        .iter()
        .find(|f| f.contains("call_panic"))
        .expect("the panicking call gets a result frame");
    assert!(
        panic_frame.contains("\"ok\":false") && panic_frame.contains("crashed"),
        "the panic must surface as a tool error: {panic_frame}"
    );
    // …the healthy sibling still ran and streamed…
    assert_eq!(invoked_ok.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        frames
            .iter()
            .any(|f| f.contains("call_ok") && f.contains("\"ok\":true")),
        "the healthy sibling's result: {frames:?}"
    );
    // …and the round continued to its final answer (the sequential
    // pre-P1-1 loop would have aborted the stream on the panic).
    assert!(body.contains("recovered"), "the turn must complete: {body}");
    let calls = captured.lock().await;
    assert_eq!(calls.len(), 2, "round 0 + the continuation: {calls:?}");
}

// Quiet "unused" lints for items only referenced via `cfg` test
// gates — the build pulls the test module unconditionally.
#[allow(dead_code)]
fn _unused(_ctx: &UserContext, _r: &AgentRegistry) {
    let _ = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
}
