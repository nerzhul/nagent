//! End-to-end tests for consolidated plan §1.3 P0-1 — persisted /
//! incremental context compaction, through the product API with a
//! mock upstream:
//!
//! 1. **Persistence**: with the proactive funnel armed (threshold 0 +
//!    `keep_last = 1`), a tool-carrying turn compacts between rounds
//!    and the raw summary + covered-through marker land in
//!    `chat_compactions` (migration `0042`). The marker points at the
//!    last `chat_messages` row the summary covers.
//! 2. **Rebuild from the summary**: the NEXT turn's upstream body
//!    starts from the persisted summary — the covered rows are not
//!    replayed even when the client re-sends them — while the UI
//!    message history keeps every row (nothing is lost for the human
//!    reader).
//! 3. **Wire-side visibility**: the compacted turn emits
//!    `event: context_compacted`, and the mid-turn continuation body
//!    carries the summary instead of the compacted-away units.
//!
//! The mock upstream mirrors `todo_write_e2e.rs`: non-streaming calls
//! are the compaction summarizer (plain JSON completion), streaming
//! calls answer per call index — rounds 0 and 1 emit a `get_datetime`
//! tool call (a turn must span three rounds so the between-rounds
//! compaction is observable), every later one a final content turn.
//! The control test runs a tool-less mock with the default keep-last
//! so no funnel can fire and the plain full replay is observable.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::post;
use nagent_server::config::{AuthBackendKind, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::testing::app_state;
use uuid::Uuid;

const USER1: &str = "Please create a todo plan for this refactor task.";
const USER2: &str = "And now?";
const SUMMARY: &str = "SUMMARY-OF-EARLIER-TURNS";

/// Mock upstream: records every request body. Non-streaming calls
/// (the compaction summarizer) get the fixed summary; streaming calls
/// answer per call index. `tool_rounds` selects the round shape:
/// `true` → the first two streaming rounds emit a `get_datetime` tool
/// call, `false` → every streaming round is a final content turn.
async fn spawn_upstream(
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
    stream_calls: Arc<std::sync::atomic::AtomicUsize>,
    tool_rounds: bool,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let captured = Arc::clone(&captured);
            let stream_calls = Arc::clone(&stream_calls);
            move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let captured = Arc::clone(&captured);
                let stream_calls = Arc::clone(&stream_calls);
                async move {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    captured.lock().await.push(parsed.clone());
                    let streaming = parsed
                        .get("stream")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    if !streaming {
                        // The compaction summarizer: plain JSON,
                        // `choices[0].message.content`.
                        let body = serde_json::json!({
                            "id": "sum",
                            "object": "chat.completion",
                            "choices": [{
                                "index": 0,
                                "message": {
                                    "role": "assistant",
                                    "content": SUMMARY
                                },
                                "finish_reason": "stop"
                            }]
                        });
                        return (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                header::HeaderValue::from_static("application/json"),
                            )],
                            body.to_string(),
                        );
                    }
                    let n = stream_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let final_turn = |id: &str| {
                        format!(
                            "data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"all done\"}},\"finish_reason\":null}}],\"usage\":{{\"prompt_tokens\":150,\"completion_tokens\":4,\"total_tokens\":154}}}}\n\n\
                             data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        )
                    };
                    let tool_round = |id: &str, prompt_tokens: u64| {
                        let chunk = serde_json::json!({
                            "id": id,
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": format!("call_{id}"),
                                        "type": "function",
                                        "function": {
                                            "name": "get_datetime",
                                            "arguments": "{}",
                                        }
                                    }]
                                },
                                "finish_reason": null,
                            }],
                            // The upstream's own usage count: with a
                            // reported count the proactive compaction
                            // gate is not in "estimated" mode, so the
                            // threshold-0 config actually fires it.
                            "usage": {
                                "prompt_tokens": prompt_tokens,
                                "completion_tokens": 8,
                                "total_tokens": prompt_tokens + 8
                            },
                        });
                        format!(
                            "data: {chunk}\n\n\
                             data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        )
                    };
                    let sse = if !tool_rounds {
                        final_turn("f")
                    } else {
                        match n {
                            0 => tool_round("dt1", 120),
                            1 => tool_round("dt2", 130),
                            _ => final_turn("f"),
                        }
                    };
                    (
                        StatusCode::OK,
                        [(
                            header::CONTENT_TYPE,
                            header::HeaderValue::from_static("text/event-stream"),
                        )],
                        sse,
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

struct Harness {
    base: String,
    token: String,
    user: Uuid,
    store: nagent_db::Db,
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
}

/// `keep_last` arms the compaction funnels (small values make any
/// tool-carrying turn compactable); `tool_rounds` selects the mock's
/// round shape.
async fn boot(tag: &str, keep_last: u32, tool_rounds: bool) -> Harness {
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
            "Compaction",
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
    let token = session.plaintext_token.clone().expect("session token");

    let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let stream_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let upstream = spawn_upstream(
        Arc::clone(&captured),
        Arc::clone(&stream_calls),
        tool_rounds,
    )
    .await;

    let mut builder = app_state();
    let cfg = Arc::make_mut(&mut builder.config);
    cfg.auth = store_cfg;
    cfg.allowed_origins.origins = vec!["https://example.com".into()];
    cfg.llm = LlmConfig {
        enabled: true,
        base_url: upstream,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        provider: LlmProvider::Ollama,
        llm_max_tool_rounds: 4,
        llm_max_auto_continues: 0,
        // Arm the proactive funnel: threshold 0 fires it on every round
        // boundary, and the fixed window keeps `resolve_context_window`
        // off the mock upstream (which serves no `/api/show` route).
        auto_compact: true,
        auto_compact_threshold_pct: 0,
        context_keep_last_messages: keep_last,
        model_context_lengths: std::collections::BTreeMap::from([(
            "llama3.1".to_string(),
            8192u64,
        )]),
        ..Default::default()
    };

    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    // `build_registry` installs process-wide IMAP/SMTP impl slots that
    // panic on a second call, so share one registry across the tests
    // in this binary (the tests/skills_llm_e2e.rs pattern).
    static REGISTRY: OnceLock<nagent_server::agents::AgentRegistry> = OnceLock::new();
    let registry = REGISTRY
        .get_or_init(|| {
            nagent_server::agents::build_registry(&cfg.agents.clone(), None, None, None, None)
        })
        .clone();
    let router = Arc::new(nagent_agents::ToolsRouter::from_registry(&registry));

    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .with_llm(llm_client)
        .with_agents(registry)
        .with_tools_router(router)
        .build();

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Harness {
        base: format!("http://{addr}"),
        token,
        user,
        store,
        captured,
    }
}

async fn post_chat(h: &Harness, sid: Uuid, messages: serde_json::Value) -> String {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/v1/chat/completions", h.base))
        .bearer_auth(&h.token)
        .header("X-Chat-Session-Id", sid.to_string())
        .json(&serde_json::json!({
            "model": "llama3.1",
            "stream": true,
            "messages": messages,
        }))
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.text().await.expect("stream body")
}

async fn mint_session(h: &Harness) -> Uuid {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/v1/chat/session", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    Uuid::parse_str(
        resp.json::<serde_json::Value>().await.unwrap()["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
}

fn is_stream(body: &serde_json::Value) -> bool {
    body.get("stream")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The summary + covered-through marker of the session's persisted
/// compaction row, if any.
async fn compaction(h: &Harness, sid: Uuid) -> Option<(String, i64)> {
    h.store
        .for_user(h.user)
        .chat_compactions()
        .get(sid)
        .await
        .expect("compactions query")
        .map(|c| (c.summary, c.covered_through))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compaction_persists_and_the_next_turn_rebuilds_from_the_summary() {
    let h = boot("chat_compaction_e2e", 1, true).await;
    let sid = mint_session(&h).await;

    // ---- Turn 1: three rounds (two tool rounds + the final answer).
    // The proactive funnel fires between rounds 1 and 2 (threshold 0,
    // keep_last 1): the user message is the compacted-away unit, the
    // tool exchange is the kept tail.
    let sse1 = post_chat(
        &h,
        sid,
        serde_json::json!([{ "role": "user", "content": USER1 }]),
    )
    .await;
    assert!(sse1.contains("[DONE]"), "turn 1 must complete: {sse1}");
    assert!(
        sse1.contains("event: context_compacted"),
        "the between-rounds compaction must surface an event: {sse1}"
    );
    assert!(
        sse1.contains("all done"),
        "the final answer must stream: {sse1}"
    );

    // The compaction row: the raw summary + the marker. The proactive
    // check runs after EVERY round drain (including the final round's),
    // so the turn's LAST compaction is the one that persists: it fires
    // after the final round with the store at user1(1), asst1(2),
    // asst2(3) — the kept tail is the second tool exchange, so the
    // summary covers through ordinal 2.
    let (summary, marker) = compaction(&h, sid).await.expect("compaction row persisted");
    assert_eq!(
        summary, SUMMARY,
        "the raw summary must persist (todo block excluded)"
    );
    assert_eq!(
        marker, 2,
        "the marker must be the last covered row (the first tool exchange)"
    );

    // The mid-turn continuation (round 2's request) carries the
    // summary instead of the compacted-away user message.
    let captured = h.captured.lock().await;
    let streams: Vec<&serde_json::Value> = captured.iter().filter(|v| is_stream(v)).collect();
    assert!(
        streams.len() >= 3,
        "turn 1 must span three streaming rounds; captured: {captured:?}"
    );
    let round2 = streams[2];
    let round2_msgs = round2["messages"].as_array().expect("messages");
    assert!(
        round2_msgs.iter().any(|m| {
            m["role"] == "system" && m["content"].as_str().is_some_and(|c| c.contains(SUMMARY))
        }),
        "round 2's body must carry the summary system message: {round2_msgs:?}"
    );
    assert!(
        !round2_msgs
            .iter()
            .any(|m| m["content"].as_str().is_some_and(|c| c.contains(USER1))),
        "the compacted-away user message must not survive into round 2: {round2_msgs:?}"
    );
    drop(captured);

    // ---- Turn 2: the client re-sends the FULL history (including the
    // covered user message). The rebuild must start from the persisted
    // summary: the covered row is skipped even though the client sent
    // it, and the pre-send gate compacts the replayed tool round into
    // a second summary (marker advances past the tool round).
    let sse2 = post_chat(
        &h,
        sid,
        serde_json::json!([
            { "role": "user", "content": USER1 },
            { "role": "assistant", "content": "" },
            { "role": "user", "content": USER2 },
        ]),
    )
    .await;
    assert!(sse2.contains("[DONE]"), "turn 2 must complete: {sse2}");

    let captured = h.captured.lock().await;
    let streams: Vec<&serde_json::Value> = captured.iter().filter(|v| is_stream(v)).collect();
    assert_eq!(
        streams.len(),
        4,
        "turn 2 adds exactly one streaming round; captured: {captured:?}"
    );
    let turn2_round0 = streams[3];
    let turn2_msgs = turn2_round0["messages"].as_array().expect("messages");
    assert!(
        turn2_msgs.iter().any(|m| {
            m["role"] == "system" && m["content"].as_str().is_some_and(|c| c.contains(SUMMARY))
        }),
        "turn 2's body must start from the persisted summary: {turn2_msgs:?}"
    );
    assert!(
        !turn2_msgs
            .iter()
            .any(|m| m["content"].as_str().is_some_and(|c| c.contains(USER1))),
        "the client-re-sent covered message must be skipped by the rebuild: {turn2_msgs:?}"
    );
    drop(captured);

    // The marker advanced: turn 2's pre-send gate compacts the
    // replayed tool round + final answer into a third summary; the
    // store then holds user1(1), asst1(2), asst2(3), asst_final(4),
    // user2(5) and the kept tail is user2 — the marker advances to 4.
    let (_, marker2) = compaction(&h, sid).await.expect("compaction row updated");
    assert_eq!(
        marker2, 4,
        "the pre-send compaction must advance the marker past the first turn's rows"
    );

    // ---- The UI keeps the full history: every row is still there,
    // covered ones included (only the LLM-facing context is compacted).
    let rows = h
        .store
        .for_user(h.user)
        .chat_messages()
        .list(sid)
        .await
        .expect("messages list");
    assert!(
        rows.iter()
            .any(|m| m.role == "user" && m.content.contains(USER1)),
        "the covered user message must survive for the UI: {rows:?}"
    );
    assert!(
        rows.iter().any(|m| m.role == "user" && m.content == USER2),
        "turn 2's user message must be persisted: {rows:?}"
    );
    assert!(
        rows.len() >= 4,
        "full history intact (user1, tool round, final, user2, final2); got {}",
        rows.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_without_compaction_rebuilds_the_full_history() {
    // Control case: tool-less mock + default keep-last → no funnel can
    // fire, no compaction row exists, and the rebuild replays the full
    // stored history even when the client sends a truncated one.
    let h = boot("chat_compaction_control", 8, false).await;
    let sid = mint_session(&h).await;

    let sse1 = post_chat(
        &h,
        sid,
        serde_json::json!([{ "role": "user", "content": USER1 }]),
    )
    .await;
    assert!(sse1.contains("[DONE]"), "the turn must complete: {sse1}");
    assert!(
        compaction(&h, sid).await.is_none(),
        "a text-only turn must not persist a compaction"
    );

    // Turn 2: the client sends ONLY the new message. The rebuild must
    // replay the full stored history (no summary row exists).
    let sse2 = post_chat(
        &h,
        sid,
        serde_json::json!([{ "role": "user", "content": USER2 }]),
    )
    .await;
    assert!(sse2.contains("[DONE]"), "turn 2 must complete: {sse2}");

    let captured = h.captured.lock().await;
    let streams: Vec<&serde_json::Value> = captured.iter().filter(|v| is_stream(v)).collect();
    assert_eq!(
        streams.len(),
        2,
        "one round per turn; captured: {captured:?}"
    );
    let msgs = streams[1]["messages"].as_array().expect("messages");
    assert!(
        msgs.iter()
            .any(|m| m["content"].as_str().is_some_and(|c| c.contains(USER1))),
        "the stored history must replay in full (the client only sent USER2): {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| {
            m["role"] == "system" && m["content"].as_str().is_some_and(|c| c.contains(SUMMARY))
        }),
        "no compaction row → no summary message: {msgs:?}"
    );
}
