//! Chat turn timeline UI, phase 4 — the persisted block timeline
//! survives a reload: a mock upstream streams a multi-round turn
//! (narration + reasoning + two tool rounds + the final answer)
//! through a bound chat session; the assistant message the server
//! persists afterwards carries the ordered `reasoning` / `text` /
//! `tool` blocks in `GET …/messages`, the legacy `content` column
//! keeps the answer only, and `reasoning` keeps the real trace only
//! (phase 2 — the narration no longer gets lumped in there).
//!
//! Harness mirrors `chat_reasoning_persist_e2e.rs` (auth-enabled app
//! state, bearer session, mock upstream) + `round_halts.rs` (stub
//! agent registry, per-call streaming responses).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::post;
use nagent_agents::AgentConfigs;
use nagent_agents::agents::{Agent, AgentError, AgentRegistry, ConfirmationDecision, UserContext};
use nagent_agents::egress::EgressPool;
use nagent_server::config::{AuthBackendKind, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

struct StubEcho;

#[async_trait]
impl Agent for StubEcho {
    fn name(&self) -> &str {
        "stub_echo"
    }
    fn description(&self) -> &str {
        "stub: echoes for the block-timeline e2e"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }
    async fn invoke(&self, _ctx: &UserContext, _args: Value) -> Result<String, AgentError> {
        Ok("{\"ok\":true}".to_string())
    }
    fn requires_confirmation(&self, _ctx: &UserContext, _args: &Value) -> ConfirmationDecision {
        ConfirmationDecision::Allow
    }
}

fn chunk(id: &str, delta: Value, finish: Option<&str>) -> String {
    let mut d = delta;
    d["finish_reason"] = match finish {
        Some(f) => json!(f),
        None => Value::Null,
    };
    format!(
        "data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{d}}}]}}\n\n"
    )
}

fn tool_delta(call_id: &str, name: &str) -> Value {
    json!({
        "tool_calls": [{
            "index": 0,
            "id": call_id,
            "type": "function",
            "function": {"name": name, "arguments": "{}"},
        }]
    })
}

/// Round 0: reasoning + narration + one tool call. Round 1: one tool
/// call with no narration. Every later round: the final answer.
fn upstream_body(call: usize) -> String {
    match call {
        0 => {
            let mut out = String::new();
            out.push_str(&chunk(
                "r0",
                json!({"role": "assistant", "reasoning": "Je pense."}),
                None,
            ));
            out.push_str(&chunk(
                "r0",
                json!({"content": "Je lis les fichiers."}),
                None,
            ));
            out.push_str(&chunk("r0", tool_delta("call_b1", "stub_echo"), None));
            out.push_str(&chunk("r0", json!({}), Some("tool_calls")));
            out.push_str("data: [DONE]\n\n");
            out
        }
        1 => {
            let mut out = String::new();
            out.push_str(&chunk("r1", tool_delta("call_b2", "stub_echo"), None));
            out.push_str(&chunk("r1", json!({}), Some("tool_calls")));
            out.push_str("data: [DONE]\n\n");
            out
        }
        _ => {
            let mut out = String::new();
            out.push_str(&chunk("r2", json!({"content": "Voici la réponse."}), None));
            out.push_str(&chunk("r2", json!({}), Some("stop")));
            out.push_str("data: [DONE]\n\n");
            out
        }
    }
}

async fn spawn_upstream() -> String {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let calls = Arc::clone(&calls);
            move || {
                let calls = Arc::clone(&calls);
                async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        upstream_body(n),
                    )
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

struct Harness {
    base: String,
    token: String,
    store: nagent_db::Db,
    user: Uuid,
}

async fn boot(tag: &str) -> Harness {
    let store_cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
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
    let opts: nagent_db::DbOptions = (&store_cfg).into();
    let store = nagent_db::Db::connect(&opts).await.expect("store connects");
    store.migrate().await.expect("migrate");
    let user = store
        .admin()
        .users
        .create(
            &format!("{tag}@example.com"),
            "Blocks",
            "local",
            Some(b"hash"),
        )
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create auth session");

    let upstream_url = spawn_upstream().await;
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "qwen3:32b".into(),
        visible_models: "\"all\"".into(),
        provider: LlmProvider::Ollama,
        ..Default::default()
    };

    let mut builder = nagent_server::testing::app_state();
    let cfg = Arc::make_mut(&mut builder.config);
    cfg.auth = store_cfg;
    cfg.llm = llm_cfg.clone();

    let mut registry =
        AgentRegistry::from_config(&AgentConfigs::default(), true, &EgressPool::new());
    registry.push_agent(StubEcho);

    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .with_llm(LlmClient::new(Arc::new(llm_cfg)).expect("llm client"))
        .with_agents(registry)
        .build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Harness {
        base: format!("http://{addr}"),
        token: session.plaintext_token.expect("session token"),
        store,
        user,
    }
}

async fn mint_session(h: &Harness) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/chat/session", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn list_messages(h: &Harness, sid: &str) -> Vec<Value> {
    let resp = reqwest::Client::new()
        .get(format!("{}/v1/chat/session/{sid}/messages", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<Value>().await.unwrap()["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_round_turn_persists_the_ordered_block_timeline() {
    let h = boot("chat_turn_blocks").await;
    let client = reqwest::Client::new();
    let sid = mint_session(&h).await;

    let resp = client
        .post(format!("{}/v1/chat/completions", h.base))
        .bearer_auth(&h.token)
        .header("X-Chat-Session-Id", &sid)
        .json(&json!({
            "model": "qwen3:32b",
            "stream": true,
            "messages": [{ "role": "user", "content": "Lis les fichiers puis réponds." }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let stream = resp.text().await.unwrap();
    assert!(
        stream.contains("[DONE]"),
        "the turn must complete: {stream}"
    );
    assert!(stream.contains("message_saved"), "{stream}");

    // Phase 5: the round-boundary frames carry the authoritative
    // per-round text; empty rounds emit nothing; the tool_call frames
    // carry the 1-based round index.
    assert!(
        stream.contains("event: round")
            && stream.contains(r#""kind":"reasoning""#)
            && stream.contains("Je pense."),
        "the reasoning round frame must be emitted: {stream}"
    );
    assert!(
        stream.contains(r#""kind":"text""#) && stream.contains("Je lis les fichiers."),
        "the narration round frame must be emitted: {stream}"
    );
    assert!(
        stream.contains("Voici la réponse."),
        "the final round frame must carry the answer: {stream}"
    );
    assert!(
        stream.contains(r#""round":1"#) && stream.contains(r#""round":2"#),
        "the tool_call frames must carry the round index: {stream}"
    );

    let messages = list_messages(&h, &sid).await;
    // The final answer is the LAST assistant row — the tool loop
    // persists one assistant row per tool-carrying round (no blocks);
    // the turn timeline lives on the final message.
    let assistant = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .expect("the assistant message");

    let blocks = assistant["blocks"].as_array().expect("blocks array");
    let kinds: Vec<&str> = blocks.iter().map(|b| b["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["reasoning", "text", "tool", "tool", "text"],
        "the timeline keeps the narration round visible between the tool calls"
    );
    let ordinals: Vec<i64> = blocks
        .iter()
        .map(|b| b["ordinal"].as_i64().unwrap())
        .collect();
    assert_eq!(ordinals, vec![0, 1, 2, 3, 4]);
    assert_eq!(blocks[0]["payload"], json!("Je pense."));
    assert_eq!(blocks[1]["payload"], json!("Je lis les fichiers."));
    assert_eq!(blocks[2]["payload"], json!({"tool_call_id": "call_b1"}));
    assert_eq!(blocks[3]["payload"], json!({"tool_call_id": "call_b2"}));
    assert_eq!(blocks[4]["payload"], json!("Voici la réponse."));

    // Legacy columns keep their contract: content = the answer,
    // reasoning = the real trace only (phase 2 — the narration
    // rounds are no longer lumped in there).
    assert_eq!(assistant["content"], json!("Voici la réponse."));
    assert_eq!(assistant["reasoning"], json!("Je pense."));

    // The tool blocks join the persisted tool-events rows.
    let resp = client
        .get(format!("{}/v1/chat/session/{sid}/tool-events", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let events = resp.json::<Value>().await.unwrap()["data"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let ids: Vec<&str> = events
        .iter()
        .filter_map(|e| e["tool_call_id"].as_str())
        .collect();
    assert!(
        ids.contains(&"call_b1") && ids.contains(&"call_b2"),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_rows_omit_the_blocks_field() {
    let h = boot("chat_turn_blocks_legacy").await;
    let sid = mint_session(&h).await;

    // A message persisted without blocks (the pre-phase-4 shape).
    let msg = nagent_db::chat_messages::NewMessage {
        id: Uuid::new_v4(),
        role: "assistant".to_string(),
        content: "legacy answer".to_string(),
        model: None,
        reasoning: Some("old trace".to_string()),
        tool_calls: None,
    };
    h.store
        .for_user(h.user)
        .chat_messages()
        .append(Uuid::parse_str(&sid).unwrap(), msg)
        .await
        .expect("append legacy message");

    let messages = list_messages(&h, &sid).await;
    let legacy = messages
        .iter()
        .find(|m| m["content"] == json!("legacy answer"))
        .expect("the legacy message");
    assert!(
        legacy.get("blocks").is_none(),
        "rows without a persisted timeline must omit the field: {legacy:?}"
    );
    assert_eq!(legacy["reasoning"], json!("old trace"));
}
