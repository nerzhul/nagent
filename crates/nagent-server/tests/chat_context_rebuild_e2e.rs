//! End-to-end tests for the session-bound context rebuild — the
//! multi-turn store replay behind the `X-Chat-Session-Id` header
//! (consolidated plan §1.3 P1-1 follow-up; the L7 stage of
//! `chat_completions`).
//!
//! The rebuild replaces the client-sent conversation tail with the
//! lossless replay of the server-side store (`chat_messages` +
//! `chat_tool_events`), so the store — not the client — is the
//! authoritative context. These tests pin:
//!
//! 1. Turn 1 persists the user row + the final assistant row and
//!    derives the session title from the first message.
//! 2. Turn 2 replays the full stored history even when the client
//!    sends only the new message (truncated tail).
//! 3. A tampered client history is ignored — the stored version wins.
//! 4. Tool exchanges replay losslessly: the assistant row's
//!    `tool_calls` (migration 0039) carries the REAL arguments and
//!    each call gets its persisted `tool` result (`content_llm`).
//! 5. No session header → the client body is kept verbatim and
//!    nothing is persisted (the pre-rebuild fallback).
//! 6. A foreign session id never leaks another user's history: the
//!    scoped read is `(user_id, session_id)`, so the foreign turn
//!    replays only its own rows.
//! 7. An archived session still rebuilds (migration 0040: the flag
//!    is UI grouping only, the binding stays intact).
//!
//! Summary-based rebuild (compaction) is owned by
//! `chat_compaction_e2e.rs`; every test here keeps the history far
//! below the compaction budget (`auto_compact` off) so no summary can
//! interfere.
//!
//! The mock upstream mirrors `chat_compaction_e2e.rs`: every request
//! body is captured so the assertions inspect what the UPSTREAM saw,
//! not what the client sent.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::post;
use nagent_server::config::{AuthBackendKind, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::testing::app_state;
use serde_json::{Value, json};
use uuid::Uuid;

const USER1: &str = "Please create a todo plan for this refactor task.";
const USER2: &str = "And now?";
const A_SECRET: &str = "A-SECRET-CONTENT-7f3a9c";
const B_MSG: &str = "B-MSG-CONTENT";

/// Mock upstream: records every request body. With `tool_round` the
/// FIRST streaming round emits a `get_datetime` tool call carrying a
/// real argument payload (`timezone: Europe/Paris`); every other
/// streaming round is a final content turn.
async fn spawn_upstream(
    captured: Arc<tokio::sync::Mutex<Vec<Value>>>,
    stream_calls: Arc<std::sync::atomic::AtomicUsize>,
    tool_round: bool,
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
                    let parsed: Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    captured.lock().await.push(parsed.clone());
                    let streaming = parsed
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !streaming {
                        // Never expected with `auto_compact` off; answer
                        // like the compaction summarizer just in case.
                        let body = json!({
                            "id": "sum",
                            "object": "chat.completion",
                            "choices": [{
                                "index": 0,
                                "message": { "role": "assistant", "content": "final" },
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
                    let tool_sse_round = |id: &str| {
                        let chunk = json!({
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
                                            "arguments": "{\"timezone\":\"Europe/Paris\"}",
                                        }
                                    }]
                                },
                                "finish_reason": null,
                            }],
                            "usage": {
                                "prompt_tokens": 120,
                                "completion_tokens": 8,
                                "total_tokens": 128
                            },
                        });
                        format!(
                            "data: {chunk}\n\n\
                             data: {{\"id\":\"{id}\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        )
                    };
                    let sse = if tool_round && n == 0 {
                        tool_sse_round("dt1")
                    } else {
                        final_turn("f")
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
    captured: Arc<tokio::sync::Mutex<Vec<Value>>>,
}

async fn boot(tag: &str, tool_round: bool) -> Harness {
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
            "Rebuild",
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
    let upstream =
        spawn_upstream(Arc::clone(&captured), Arc::clone(&stream_calls), tool_round).await;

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
        // The rebuild path is tested in isolation: no compaction
        // funnel can fire, so no summary row interferes with the
        // plain replay assertions.
        auto_compact: false,
        // Pin the window so `resolve_context_window` never probes the
        // mock upstream (which serves no `/api/show` route).
        model_context_lengths: std::collections::BTreeMap::from([(
            "llama3.1".to_string(),
            8192u64,
        )]),
        ..Default::default()
    };

    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    // `build_registry` installs process-wide IMAP/SMTP impl slots that
    // panic on a second call, so share one registry across the tests
    // in this binary (the chat_compaction_e2e.rs pattern).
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

/// POST a chat turn. `sid = None` omits the session header entirely
/// (the unbound fallback path).
async fn post_chat_raw(base: &str, token: &str, sid: Option<Uuid>, messages: Value) -> String {
    let client = reqwest::Client::new();
    let mut req = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(token)
        .json(&json!({
            "model": "llama3.1",
            "stream": true,
            "messages": messages,
        }));
    if let Some(sid) = sid {
        req = req.header("X-Chat-Session-Id", sid.to_string());
    }
    let resp = req.send().await.expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.text().await.expect("stream body")
}

async fn post_chat(h: &Harness, sid: Uuid, messages: Value) -> String {
    post_chat_raw(&h.base, &h.token, Some(sid), messages).await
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
    Uuid::parse_str(resp.json::<Value>().await.unwrap()["id"].as_str().unwrap()).unwrap()
}

/// A second identity on the SAME store (cross-user scenarios).
async fn second_identity(h: &Harness) -> (Uuid, String) {
    let user = h
        .store
        .admin()
        .users
        .create(
            &format!("other_{}@example.com", Uuid::new_v4()),
            "Other",
            "local",
            Some(b"hash"),
        )
        .await
        .expect("create second user");
    let session = h
        .store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create second auth session");
    (user, session.plaintext_token.clone().expect("token"))
}

fn is_stream(body: &Value) -> bool {
    body.get("stream").and_then(Value::as_bool).unwrap_or(false)
}

/// The streaming bodies captured so far, in order.
async fn streams(h: &Harness) -> Vec<Value> {
    h.captured
        .lock()
        .await
        .iter()
        .filter(|v| is_stream(v))
        .cloned()
        .collect()
}

/// The conversation tail of an upstream body — the injected system
/// blocks (admin prompt, …) live at the head and are not the subject
/// of the rebuild assertions.
fn conv(body: &Value) -> Vec<Value> {
    let arr = body["messages"].as_array().expect("messages");
    arr.iter()
        .skip_while(|m| m["role"] == "system")
        .cloned()
        .collect()
}

async fn rows(h: &Harness, sid: Uuid) -> Vec<nagent_db::chat_messages::MessageRecord> {
    h.store
        .for_user(h.user)
        .chat_messages()
        .list(sid)
        .await
        .expect("messages list")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_turn_persists_both_rows_and_derives_the_title() {
    let h = boot("chat_context_rebuild_basic", false).await;
    let sid = mint_session(&h).await;

    let sse = post_chat(&h, sid, json!([{ "role": "user", "content": USER1 }])).await;
    assert!(sse.contains("[DONE]"), "the turn must complete: {sse}");

    let rows = rows(&h, sid).await;
    assert!(
        rows.iter().any(|m| m.role == "user" && m.content == USER1),
        "the user message must persist: {rows:?}"
    );
    assert!(
        rows.iter()
            .any(|m| m.role == "assistant" && !m.content.is_empty()),
        "the final assistant message must persist: {rows:?}"
    );

    // Migration 0028: the session title derives from the first user
    // message when it is still empty.
    let titles = h
        .store
        .raw_query_text_vec(&format!(
            "SELECT title FROM chat_sessions WHERE id = '{}'",
            sid
        ))
        .await
        .expect("title query");
    assert_eq!(titles.len(), 1);
    assert_eq!(
        titles[0], USER1,
        "the title must derive from the first user message"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_turn_replays_the_stored_history_not_the_client_tail() {
    let h = boot("chat_context_rebuild_replay", false).await;
    let sid = mint_session(&h).await;

    post_chat(&h, sid, json!([{ "role": "user", "content": USER1 }])).await;
    // Turn 2: the client sends ONLY the new message — the truncated
    // tail is the realistic browser behavior after a reload.
    post_chat(&h, sid, json!([{ "role": "user", "content": USER2 }])).await;

    let streams = streams(&h).await;
    assert_eq!(streams.len(), 2, "one streaming round per turn");
    let msgs = conv(&streams[1]);
    assert_eq!(
        msgs.len(),
        3,
        "the replay must carry turn 1 + turn 2: {msgs:?}"
    );
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(
        msgs[0]["content"], USER1,
        "turn 1's user message must replay from the store"
    );
    assert_eq!(msgs[1]["role"], "assistant");
    assert!(
        msgs[1]["content"].as_str().is_some_and(|c| !c.is_empty()),
        "turn 1's assistant answer must replay: {msgs:?}"
    );
    assert_eq!(msgs[2]["role"], "user");
    assert_eq!(msgs[2]["content"], USER2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tampered_client_history_is_ignored() {
    let h = boot("chat_context_rebuild_tamper", false).await;
    let sid = mint_session(&h).await;

    post_chat(&h, sid, json!([{ "role": "user", "content": USER1 }])).await;
    // Turn 2: the client fabricates a different history. The rebuild
    // keeps only the leading system blocks and replaces the whole
    // tail with the store replay — the fabrications must not survive.
    post_chat(
        &h,
        sid,
        json!([
            { "role": "user", "content": "FABRICATED-PAST" },
            { "role": "assistant", "content": "FABRICATED-REPLY" },
            { "role": "user", "content": USER2 },
        ]),
    )
    .await;

    let streams = streams(&h).await;
    let msgs = conv(&streams[1]);
    assert!(
        msgs.iter().any(|m| m["content"].as_str() == Some(USER1)),
        "the stored history must win: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m["content"]
            .as_str()
            .is_some_and(|c| c.contains("FABRICATED"))),
        "the client-sent fabrications must be dropped by the rebuild: {msgs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_exchange_replays_losslessly_with_real_arguments() {
    let h = boot("chat_context_rebuild_tool", true).await;
    let sid = mint_session(&h).await;

    // Turn 1 spans two rounds: a `get_datetime` tool round + the final
    // answer. Turn 2 must replay the whole exchange losslessly.
    post_chat(&h, sid, json!([{ "role": "user", "content": USER1 }])).await;
    post_chat(&h, sid, json!([{ "role": "user", "content": USER2 }])).await;

    let streams = streams(&h).await;
    assert_eq!(streams.len(), 3, "turn 1 spans two rounds, turn 2 one");

    // The mid-turn round (after dispatch) already carries the tool
    // exchange in the live body.
    let mid = conv(&streams[1]);
    assert!(
        mid.iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "call_dt1"),
        "the dispatched tool result must be in the mid-turn body: {mid:?}"
    );

    // Turn 2's round 0: the store replay of the tool exchange.
    let msgs = conv(&streams[2]);
    assert_eq!(
        msgs.len(),
        5,
        "user, assistant(tool_calls), tool, assistant, user: {msgs:?}"
    );
    assert_eq!(msgs[0]["content"], USER1);
    let tool_calls = msgs[1]["tool_calls"]
        .as_array()
        .expect("assistant tool_calls");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["id"], "call_dt1");
    assert_eq!(tool_calls[0]["function"]["name"], "get_datetime");
    // The REAL arguments survive — the client used to synthesize
    // `arguments: "{}"`; migration 0039 persists the wire payload.
    assert_eq!(
        tool_calls[0]["function"]["arguments"], "{\"timezone\":\"Europe/Paris\"}",
        "the persisted arguments must replay verbatim"
    );
    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_call_id"], "call_dt1");
    assert!(
        msgs[2]["content"].as_str().is_some_and(|c| !c.is_empty()),
        "the persisted tool result (content_llm) must replay: {msgs:?}"
    );
    assert_eq!(msgs[4]["content"], USER2);

    // The DB side: the assistant row carries the tool_calls JSON.
    let rows = rows(&h, sid).await;
    assert!(
        rows.iter().any(|m| {
            m.role == "assistant"
                && m.tool_calls
                    .as_deref()
                    .is_some_and(|t| t.contains("Europe/Paris"))
        }),
        "the assistant row must persist the tool_calls payload: {rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_session_header_keeps_the_client_body_and_persists_nothing() {
    let h = boot("chat_context_rebuild_orphan", false).await;

    let sse = post_chat_raw(
        &h.base,
        &h.token,
        None,
        json!([{ "role": "user", "content": "ORPHAN-MSG" }]),
    )
    .await;
    assert!(sse.contains("[DONE]"), "the turn must complete: {sse}");

    let streams = streams(&h).await;
    assert_eq!(streams.len(), 1);
    let msgs = conv(&streams[0]);
    assert!(
        msgs.iter()
            .any(|m| m["content"].as_str() == Some("ORPHAN-MSG")),
        "without a session the client body is the context: {msgs:?}"
    );

    // Nothing persisted anywhere: no session, no messages.
    let msg_count: i64 = h
        .store
        .raw_query_scalar_i64(&format!(
            "SELECT COUNT(*) FROM chat_messages WHERE user_id = '{}'",
            h.user
        ))
        .await
        .expect("count");
    assert_eq!(msg_count, 0, "an unbound turn must not persist messages");
    let session_count: i64 = h
        .store
        .raw_query_scalar_i64("SELECT COUNT(*) FROM chat_sessions")
        .await
        .expect("count");
    assert_eq!(session_count, 0, "an unbound turn must not create sessions");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_foreign_session_id_never_leaks_history() {
    let h = boot("chat_context_rebuild_cross", false).await;
    let sid = mint_session(&h).await;

    // User A seeds the session with secret content.
    post_chat(&h, sid, json!([{ "role": "user", "content": A_SECRET }])).await;

    // User B replays a turn under A's session id. The scoped read is
    // `(user_id, session_id)`, so B's rebuild sees only B's own rows —
    // A's history must not appear anywhere in B's upstream body.
    let (user_b, token_b) = second_identity(&h).await;
    let sse_b = post_chat_raw(
        &h.base,
        &token_b,
        Some(sid),
        json!([{ "role": "user", "content": B_MSG }]),
    )
    .await;
    assert!(
        sse_b.contains("[DONE]"),
        "the foreign turn must still run: {sse_b}"
    );

    let streams = streams(&h).await;
    assert_eq!(streams.len(), 2, "one round per user turn");
    assert!(
        !streams[1].to_string().contains(A_SECRET),
        "user A's history must never reach user B's turn"
    );
    let msgs = conv(&streams[1]);
    assert!(
        msgs.iter().any(|m| m["content"].as_str() == Some(B_MSG)),
        "B's own message is the only replayed history: {msgs:?}"
    );

    // Write-side behavior pinned: B's rows land scoped to (B, A_sid)
    // (the FK enforces row existence, not ownership), while A's rows
    // stay scoped to A — the read-side scoping is what keeps the
    // histories apart.
    let a_rows: i64 = h
        .store
        .raw_query_scalar_i64(&format!(
            "SELECT COUNT(*) FROM chat_messages WHERE session_id = '{sid}' AND user_id = '{}'",
            h.user
        ))
        .await
        .expect("a rows");
    let b_rows: i64 = h
        .store
        .raw_query_scalar_i64(&format!(
            "SELECT COUNT(*) FROM chat_messages WHERE session_id = '{sid}' AND user_id = '{user_b}'"
        ))
        .await
        .expect("b rows");
    assert!(a_rows >= 2, "A's turn must persist under A: {a_rows}");
    assert!(b_rows >= 1, "B's turn persists scoped to B: {b_rows}");
    let leaked: i64 = h
        .store
        .raw_query_scalar_i64(&format!(
            "SELECT COUNT(*) FROM chat_messages WHERE user_id = '{user_b}' AND content LIKE '%A-SECRET%'"
        ))
        .await
        .expect("leak scan");
    assert_eq!(leaked, 0, "no A content may ever be stored under B");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_session_still_rebuilds() {
    let h = boot("chat_context_rebuild_archived", false).await;
    let sid = mint_session(&h).await;

    post_chat(&h, sid, json!([{ "role": "user", "content": USER1 }])).await;

    // Migration 0040 (X1): archiving is a sidebar grouping flag; the
    // `(user, session)` binding stays intact, so the rebuild must
    // keep working on an archived session. Bearer auth skips CSRF.
    let resp = reqwest::Client::new()
        .patch(format!("{}/v1/chat/session/{}/archive", h.base, sid))
        .bearer_auth(&h.token)
        .json(&json!({ "archived": true }))
        .send()
        .await
        .expect("archive");
    assert!(
        resp.status().is_success(),
        "archive must succeed: {}",
        resp.status()
    );

    let archived: i64 = h
        .store
        .raw_query_scalar_i64(&format!(
            "SELECT archived FROM chat_sessions WHERE id = '{}'",
            sid
        ))
        .await
        .expect("flag");
    assert_eq!(archived, 1, "the archive flag must be set");

    post_chat(&h, sid, json!([{ "role": "user", "content": USER2 }])).await;

    let streams = streams(&h).await;
    assert_eq!(streams.len(), 2);
    let msgs = conv(&streams[1]);
    assert!(
        msgs.iter().any(|m| m["content"].as_str() == Some(USER1)),
        "an archived session must still replay its history: {msgs:?}"
    );
}
