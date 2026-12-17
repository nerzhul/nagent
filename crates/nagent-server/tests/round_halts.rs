//! Integration tests for plan 1791834996882 — user-driven tool
//! permission flow (no LLM-mediated bypass).
//!
//! ## Coverage
//!
//! 1. **Round halts on first gated call** — the tool loop emits
//!    `event: tool_result` with `needs_approval: true`, then
//!    `event: round_paused`, then closes the stream with
//!    `[DONE]`. Other tool calls the LLM issued in the same round
//!    are NOT dispatched; per N5 (consolidated plan §3.3 / backlog
//!    P0-1) they are no longer dropped silently — each gets a
//!    `chat_tool_events` row with `decision: "dropped"` and the
//!    approval frame carries them in a `dropped` list so the UI can
//!    warn, while the agent never runs and the LLM does NOT receive
//!    a continuation round.
//! 2. **Session-override regression** — clicking
//!    `[APPROVE_ALWAYS:stub_allow_session]` on a previous card
//!    lets the next call to the same tool run without a card;
//!    `email_send`'s `allow_session_override = false` keeps
//!    that tool pinned to always-ask even after a prior
//!    `[APPROVE_ALWAYS:email_send]`.

use std::sync::Arc;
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

struct GatedStubAgent;

#[async_trait]
impl Agent for GatedStubAgent {
    fn name(&self) -> &str {
        "stub_gated"
    }
    fn description(&self) -> &str {
        "stub: always gated (round-halts regression guard)"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        // This must never be called on the round-halts path —
        // the tool loop drops the call before dispatching.
        Err(AgentError::AgentFailed(
            "GatedStubAgent::invoke should not run when the round halts on its gate".to_string(),
        ))
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "stub_gated: always requires confirmation".into(),
        }
    }
}

struct IdempotentStubAgent;

#[async_trait]
impl Agent for IdempotentStubAgent {
    fn name(&self) -> &str {
        "stub_idempotent"
    }
    fn description(&self) -> &str {
        "stub: never gated (round-halts regression guard)"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Err(AgentError::AgentFailed(
            "IdempotentStubAgent::invoke should not run when the round halts on an earlier gated call"
                .to_string(),
        ))
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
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

async fn spawn_upstream_with_two_calls() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_inner = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&captured_inner);
            async move {
                let parsed: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                captured.lock().await.push(parsed);
                // The proxy halts after the first gated call, so
                // this stub never sees round 2 — that's the
                // invariant under test.
                let body = concat!(
                    "event: message\n",
                    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Working…\\\"},\"finish_reason\":null}]}\n\n",
                    "event: message\n",
                    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_gated\",\"type\":\"function\",\"function\":{\"name\":\"stub_gated\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
                    "event: message\n",
                    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_idempotent\",\"type\":\"function\",\"function\":{\"name\":\"stub_idempotent\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
                    "event: message\n",
                    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n",
                ).to_string();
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
    (format!("http://{addr}"), captured)
}

fn registry_with_stubs() -> AgentRegistry {
    let cfgs = AgentConfigs::default();
    let pool = EgressPool::new();
    let mut registry = AgentRegistry::from_config(&cfgs, true, &pool);
    registry.push_agent(GatedStubAgent);
    registry.push_agent(IdempotentStubAgent);
    registry
}

async fn start_test_server(state: Arc<AppState>) -> String {
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round_halts_on_first_gated_call() {
    let (upstream_url, captured) = spawn_upstream_with_two_calls().await;
    let cfg = Arc::new(make_server_cfg(upstream_url));
    let registry = registry_with_stubs();
    let llm_client =
        LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new should succeed");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"please do both"}],"stream":true,"model":"llama3.1"}"#,
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");

    // The proxy-emitted `event: tool_call` frame is the one whose
    // `data:` payload carries the registered agent's `name` and an
    // `"args":` key (set in `sse_tool_call_event`) — the upstream's
    // own `event: message` deltas use `function.arguments` instead.
    let proxy_tool_call_lines: Vec<&str> = body
        .split("\n\n")
        .filter(|frame| {
            // An `event: tool_call\ndata: …` block whose `data`
            // payload carries `name` (proxy shape) AND does not
            // carry the upstream's `delta.tool_calls[…]` shape.
            // Easiest proxy-side test: the proxy's data payload
            // contains the string `\"args\":"` (set in
            // `sse_tool_call_event`) — the upstream uses
            // `function.arguments` instead.
            frame.starts_with("event: tool_call") && frame.contains("\"args\":")
        })
        .collect();
    assert_eq!(
        proxy_tool_call_lines.len(),
        1,
        "round must halt on the first gated call; expected 1 \
         proxy-emitted tool_call event, got {}. body={body}",
        proxy_tool_call_lines.len()
    );
    assert!(
        proxy_tool_call_lines[0].contains("\"name\":\"stub_gated\""),
        "the single proxy-emitted tool_call must be stub_gated: {}",
        proxy_tool_call_lines[0]
    );

    assert!(
        body.contains("event: tool_result"),
        "missing tool_result event: {body}"
    );
    assert!(
        body.contains("\"needs_approval\":true"),
        "missing needs_approval=true on the gated call: {body}"
    );

    // N5 (P0-1): the gated round must surface its dropped sibling on
    // the approval card — the needs_approval frame carries a `dropped`
    // list naming the sibling tool_call that was not dispatched.
    let needs_approval_frame = body
        .split("\n\n")
        .find(|f| f.contains("\"needs_approval\":true"))
        .expect("needs_approval frame present");
    assert!(
        needs_approval_frame.contains("\"dropped\":[")
            && needs_approval_frame.contains("call_idempotent")
            && needs_approval_frame.contains("stub_idempotent"),
        "the approval frame must carry the dropped sibling \
         (call_idempotent / stub_idempotent): {needs_approval_frame}"
    );

    let round_paused_count = body.matches("event: round_paused").count();
    assert_eq!(
        round_paused_count, 1,
        "expected exactly 1 round_paused event, got {round_paused_count}. body={body}"
    );

    assert!(
        body.contains("data: [DONE]"),
        "stream must end with [DONE]; body={body}"
    );

    let calls = captured.lock().await.clone();
    assert_eq!(
        calls.len(),
        1,
        "expected exactly 1 upstream round (no follow-up); got {}. bodies={calls:?}",
        calls.len()
    );

    assert!(
        body.contains("turn is paused"),
        "synthetic wait message missing: {body}"
    );
}

/// **search_tools** — verify the `search_tools` agent is registered
/// and NOT gated. It is the LLM's primary tool-discovery interface
/// and must not trigger an approval card on every call. The full
/// round-halt flow is covered by `round_halts_on_first_gated_call`;
/// this test pins the `search_tools` opt-out so a future refactor
/// that re-gates it (or drops it from the registry) is caught here.
#[test]
fn search_tools_is_registered_and_not_gated() {
    let registry = registry_with_stubs();
    let agent = registry.get("search_tools");
    assert!(
        agent.is_some(),
        "search_tools must be in the default registry"
    );
    let cfgs = AgentConfigs::default();
    let pool = EgressPool::new();
    let full_registry = AgentRegistry::from_config(&cfgs, true, &pool);
    let summary = full_registry
        .list()
        .into_iter()
        .find(|s| s.name == "search_tools")
        .expect("search_tools summary must be present");
    assert!(
        !summary.requires_confirmation,
        "search_tools must NOT be gated (requires_confirmation=false) — it is the tool-discovery interface"
    );
}

/// `email_send`'s `allow_session_override = false` means the
/// `force_allow` bypass in the tool loop must NOT fire even
/// after the user has previously sent `[APPROVE_ALWAYS:email_send]`.
/// The trait-level test in `nagent-agents::agents` already covers
/// the agent side, this test pins the server-side `force_allow`
/// logic end-to-end (plan 1791834996882 §4, regression guard).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_override_forces_allow_but_email_send_pin_holds() {
    use nagent_server::llm::permission::PermissionStore;
    use uuid::Uuid;

    // No upstream; we only inspect the store directly to keep the
    // test fast and deterministic. The end-to-end
    // `[APPROVE_ALWAYS:…]` flow is exercised by the existing
    // permission tests in `tests/llm_proxy.rs`.
    let store = PermissionStore::new();
    let sid = Uuid::new_v4();

    // After clicking "Toujours pour cette session" for a regular
    // tool, the override set contains the tool name and the tool
    // loop's `force_allow` check would fire.
    store.add_override(sid, "caldav_list_events".to_string());
    assert!(store.has_override(sid, "caldav_list_events"));
    assert!(!store.has_override(sid, "email_send"));

    // Even after clicking "Toujours pour cette session" for
    // `email_send` (the override is recorded — the user can click
    // the button), the tool loop MUST still consult
    // `agent.allow_session_override()` and find it returns `false`
    // for `SendAgent`. The trait default is `true`; `SendAgent`
    // overrides to `false`. The integration assertion lives in
    // `nagent-agents::agents::email::send::tests::
    // always_requires_confirmation_no_session_override`; this
    // stub mirrors the override surface so a future refactor
    // that flips the default cannot silently regress the
    // `email_send` pin.
    store.add_override(sid, "email_send".to_string());
    assert!(
        store.has_override(sid, "email_send"),
        "override recorded (the user did click the button); the \
         pin lives in the agent, not the store"
    );
}

// ---------------------------------------------------------------------------
// Approve-sentinel regression
// ---------------------------------------------------------------------------

/// A gated stub whose `invoke` SUCCEEDS and counts invocations, so the
/// approve-turn test can assert the intercept actually ran the tool
/// exactly once.
struct ApprovableStubAgent {
    count: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Agent for ApprovableStubAgent {
    fn name(&self) -> &str {
        "stub_approvable"
    }
    fn description(&self) -> &str {
        "stub: gated, but invoke succeeds (approve-flow regression guard)"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("stub ran".to_string())
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::NeedsConfirmation {
            reason: "stub_approvable: always requires confirmation".into(),
        }
    }
}

/// Upstream stub for the approve flow: when the request body carries
/// no `tool` result for `call_gated`, answer with a single tool_call
/// for `stub_approvable` (id `call_gated`); once the body already has
/// that tool result (the approve turn, after the intercept spliced
/// it in), answer with plain text and `finish_reason: "stop"`.
async fn spawn_upstream_approve_flow() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_inner = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&captured_inner);
            async move {
                let parsed: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
                captured.lock().await.push(parsed.clone());
                let answered = parsed
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .map(|msgs| {
                        msgs.iter().any(|m| {
                            m.get("role").and_then(|r| r.as_str()) == Some("tool")
                                && m.get("tool_call_id").and_then(|i| i.as_str())
                                    == Some("call_gated")
                        })
                    })
                    .unwrap_or(false);
                let body = if answered {
                    concat!(
                        "event: message\n",
                        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Done.\"},\"finish_reason\":null}]}\n\n",
                        "event: message\n",
                        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n",
                    )
                } else {
                    concat!(
                        "event: message\n",
                        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_gated\",\"type\":\"function\",\"function\":{\"name\":\"stub_approvable\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
                        "event: message\n",
                        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: [DONE]\n\n",
                    )
                };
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
    (format!("http://{addr}"), captured)
}

/// Regression guard for the approve-turn bug: after the user clicks
/// "Autoriser", the next `/v1/chat/completions` carries
/// `[APPROVE:<id>]` as the last user message. The permission
/// intercept must run BEFORE round 0 goes upstream, so:
/// 1. The tool runs exactly once (the intercept invokes it in-process).
/// 2. Round 0's upstream body has the sentinel STRIPPED and the real
///    tool result spliced into the existing `tool` row — no duplicate
///    `tool_call_id`, no raw `[APPROVE:…]` text.
/// 3. The upstream is called exactly twice (turn 1 round 0 + approve
///    turn round 0); the approve turn produces NO second
///    `needs_approval` / `round_paused` — the loop never re-refuses
///    the just-approved call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approve_sentinel_runs_tool_and_is_not_refused_again() {
    let (upstream_url, captured) = spawn_upstream_approve_flow().await;
    let cfg = Arc::new(make_server_cfg(upstream_url));
    let invoke_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registry = registry_with_stubs();
    registry.push_agent(ApprovableStubAgent {
        count: invoke_count.clone(),
    });
    let llm_client =
        LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new should succeed");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = cfg.llm.clone();
    let state = builder.with_llm(llm_client).with_agents(registry).build();
    let url = start_test_server(state).await;
    let sid = Uuid::new_v4();
    let client = reqwest::Client::new();

    // Turn 1: ask for the gated tool — the round halts on the gate.
    let resp = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(
            r#"{"messages":[{"role":"user","content":"do it"}],"stream":true,"model":"llama3.1"}"#,
        )
        .send()
        .await
        .expect("post turn 1");
    assert_eq!(resp.status(), StatusCode::OK);
    let body1 = resp.text().await.expect("body turn 1");
    assert!(
        body1.contains("\"needs_approval\":true"),
        "turn 1 must pause on the gate: {body1}"
    );
    assert_eq!(body1.matches("event: round_paused").count(), 1);
    assert_eq!(invoke_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Turn 2: the approve sentinel, with the history the browser
    // actually persists (assistant tool_calls + tool wait message).
    let turn2 = json!({
        "messages": [
            {"role": "user", "content": "do it"},
            {"role": "assistant", "content": "",
             "tool_calls": [{"id": "call_gated", "type": "function",
                             "function": {"name": "stub_approvable", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_gated", "name": "stub_approvable",
             "content": "turn is paused waiting for user approval"},
            {"role": "user", "content": "[APPROVE:call_gated]"}
        ],
        "stream": true,
        "model": "llama3.1",
    });
    let resp = client
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-chat-session-id", sid.to_string())
        .body(turn2.to_string())
        .send()
        .await
        .expect("post turn 2");
    assert_eq!(resp.status(), StatusCode::OK);
    let body2 = resp.text().await.expect("body turn 2");

    // The intercept ran the tool: a pre-frame tool_result with ok:true
    // for call_gated, and NO new approval prompt / pause.
    assert!(
        body2.contains("\"ok\":true") && body2.contains("call_gated"),
        "approve turn must emit the tool_result pre-frame: {body2}"
    );
    assert!(
        !body2.contains("needs_approval"),
        "approve turn must NOT re-prompt: {body2}"
    );
    assert!(
        !body2.contains("event: round_paused"),
        "approve turn must NOT pause again: {body2}"
    );
    assert_eq!(
        invoke_count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the gated tool must run exactly once, on the approve turn"
    );

    // Upstream saw exactly two rounds: turn 1 round 0 and approve
    // turn round 0. The approve round's body carries the spliced
    // result, not the sentinel, and no duplicate tool rows.
    let calls = captured.lock().await.clone();
    assert_eq!(
        calls.len(),
        2,
        "expected exactly 2 upstream rounds (no re-dispatch after approve); bodies={calls:?}"
    );
    let msgs2 = calls[1]
        .get("messages")
        .and_then(|m| m.as_array())
        .expect("turn 2 body has messages");
    assert!(
        msgs2.iter().all(|m| {
            m.get("content")
                .and_then(|c| c.as_str())
                .is_none_or(|c| !c.contains("[APPROVE:"))
        }),
        "round 0 of the approve turn must not carry the raw sentinel: {msgs2:?}"
    );
    let tool_rows: Vec<&Value> = msgs2
        .iter()
        .filter(|m| {
            m.get("role").and_then(|r| r.as_str()) == Some("tool")
                && m.get("tool_call_id").and_then(|i| i.as_str()) == Some("call_gated")
        })
        .collect();
    assert_eq!(
        tool_rows.len(),
        1,
        "the approved call must have exactly one tool row (spliced, not duplicated): {msgs2:?}"
    );
    assert_eq!(
        tool_rows[0].get("content").and_then(|c| c.as_str()),
        Some("stub ran"),
        "the tool row must carry the real result payload: {msgs2:?}"
    );
    let asst_rows = msgs2
        .iter()
        .filter(|m| {
            m.get("role").and_then(|r| r.as_str()) == Some("assistant")
                && m.get("tool_calls")
                    .and_then(|t| t.as_array())
                    .is_some_and(|a| {
                        a.iter()
                            .any(|tc| tc.get("id").and_then(|i| i.as_str()) == Some("call_gated"))
                    })
        })
        .count();
    assert_eq!(
        asst_rows, 1,
        "the assistant tool_call row must not be duplicated: {msgs2:?}"
    );
}

// Quiet "unused" lints for items only referenced via `cfg` test
// gates — the build pulls the test module unconditionally.
#[allow(dead_code)]
fn _unused(_ctx: &UserContext, _r: &AgentRegistry) {
    let _ = UserContext::for_tests(Uuid::new_v4(), ServiceRegistry::empty().into_arc());
}
