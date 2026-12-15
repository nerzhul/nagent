#![cfg(feature = "todo-write-agent")]

//! End-to-end tests for the `todo_write` per-session task-progress
//! tool (consolidated plan P1-8, plan 1797333400000 §5.2), through
//! the product API with a mock upstream:
//!
//! 1. **Discovery + dispatch + echo**: round 0 ships the discovery
//!    surface only (`search_tools`, plan 1791317253718 — the same
//!    posture every non-pinned tool has); the model calls
//!    `todo_write`, the dispatch writes the store, and the tool
//!    result echoes the full list + `progress` through the SSE
//!    stream. From round 1 on, `todo_write` is back in the
//!    server-declared `tools=[]` through the three converging paths
//!    (BM25 pre-select on a todo/plan-y message, the `DiscoveredTools`
//!    set, and the `tool_calls[]` history names) — the schema-cache
//!    trap regression net.
//! 2. (folded into 1)
//! 3. **Compaction re-injection** (phase 2): with the proactive
//!    funnel armed (threshold 0 + `keep_last = 1`), the tool-loop
//!    turn compacts between rounds and the next upstream request
//!    carries the `<todo_list source="todo_write">` block appended
//!    to the summary. The manual `/compact` path forces the same
//!    funnel (`force_compact`), so this covers it by construction.
//! 4. **Cross-user isolation**: the store key is the authenticated
//!    `(user, session)` pair — user B replaying A's session header
//!    can never surface (or clobber) A's list.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode, header};
use axum::routing::post;
use nagent_agents::ToolsRouter;
use nagent_agents::agents::todo_store::TodoStore;
use tower::ServiceExt;
use uuid::Uuid;

/// Distinctive item contents the mock writes, so a leak between
/// users (or sessions) is unmistakable in a captured request body.
const ITEMS: [(&str, &str, &str); 3] = [
    ("alpha-step", "completed", "high"),
    ("beta-step", "in_progress", "high"),
    ("gamma-step", "pending", "medium"),
];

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
    app: Router,
    bearer: String,
    /// User A's id — the store key half of A's writes.
    user: Uuid,
    session: Uuid,
    todo_store: Arc<TodoStore>,
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
}

struct Peers {
    user: Uuid,
    session: Uuid,
    bearer: String,
}

/// Mock upstream: records every request body. Non-streaming calls
/// (the compaction summarizer) get a plain JSON completion; streaming
/// calls answer per call index — the first streaming call emits a
/// `todo_write` tool call, every later one a final content turn.
async fn spawn_todo_upstream(
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
    stream_calls: Arc<std::sync::atomic::AtomicUsize>,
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
                                    "content": "SUMMARY-OF-EARLIER-TURNS"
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
                    // Three-round shape: the proactive compaction
                    // fires between tool rounds (the round's own tool
                    // round is appended to the body only AFTER the
                    // check), so a two-round turn would compact on
                    // the final round — after the last request was
                    // already sent — and the compacted body would
                    // never be observable. Round 1 therefore emits a
                    // second harmless tool call.
                    let sse = if n == 0 {
                        let items: Vec<serde_json::Value> = ITEMS
                            .iter()
                            .map(|(content, status, priority)| {
                                serde_json::json!({
                                    "content": content,
                                    "status": status,
                                    "priority": priority,
                                })
                            })
                            .collect();
                        let args = serde_json::Value::String(
                            serde_json::to_string(&serde_json::json!({ "items": items }))
                                .unwrap(),
                        );
                        let tool_call_chunk = serde_json::json!({
                            "id": "1",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_todo",
                                        "type": "function",
                                        "function": {
                                            "name": "todo_write",
                                            "arguments": args,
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
                                "prompt_tokens": 120,
                                "completion_tokens": 8,
                                "total_tokens": 128
                            },
                        });
                        format!(
                            "data: {tool_call_chunk}\n\n\
                             data: {{\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        )
                    } else if n == 1 {
                        let datetime_chunk = serde_json::json!({
                            "id": "2",
                            "object": "chat.completion.chunk",
                            "choices": [{
                                "index": 0,
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_dt",
                                        "type": "function",
                                        "function": {
                                            "name": "get_datetime",
                                            "arguments": "{}",
                                        }
                                    }]
                                },
                                "finish_reason": null,
                            }],
                            "usage": {
                                "prompt_tokens": 130,
                                "completion_tokens": 6,
                                "total_tokens": 136
                            },
                        });
                        format!(
                            "data: {datetime_chunk}\n\n\
                             data: {{\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        )
                    } else {
                        "data: {\"id\":\"3\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"all done\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":150,\"completion_tokens\":4,\"total_tokens\":154}}\n\n\
                         data: {\"id\":\"3\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n"
                            .to_string()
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

async fn boot(tag: &str) -> (Harness, Peers) {
    let store = temp_store(tag).await;
    let user = store
        .admin()
        .users
        .create(&format!("{tag}-a@example.com"), "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let session_a_row = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create auth session A");
    let token_a = session_a_row.plaintext_token.clone().expect("token A");

    let user_b = store
        .admin()
        .users
        .create(&format!("{tag}-b@example.com"), "B", "local", Some(b"hash"))
        .await
        .expect("create user B");
    let session_b_row = store
        .admin()
        .sessions
        .create(user_b, Duration::from_secs(3600), None, None)
        .await
        .expect("create auth session B");
    let token_b = session_b_row.plaintext_token.clone().expect("token B");

    let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let stream_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let upstream = spawn_todo_upstream(Arc::clone(&captured), Arc::clone(&stream_calls)).await;

    let todo_store = Arc::new(TodoStore::new());

    let mut builder = nagent_server::testing::app_state();
    let cfg = Arc::make_mut(&mut builder.config);
    cfg.auth.enabled = true;
    cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
    cfg.auth.public_url = "https://example.com".into();
    cfg.allowed_origins.origins = vec!["https://example.com".into()];
    cfg.auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:{tag}_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };
    cfg.llm.enabled = true;
    cfg.llm.base_url = upstream;
    cfg.llm.default_model = "llama3.1".into();
    cfg.llm.llm_max_tool_rounds = 4;
    cfg.llm.llm_max_auto_continues = 0;
    // Arm the proactive funnel unconditionally: threshold 0 fires it
    // on every round boundary, and `keep_last = 1` makes any
    // tool-carrying turn compactable between rounds. The manual
    // `/compact` path forces the same funnel, so the summary
    // re-injection is covered by construction.
    cfg.llm.auto_compact = true;
    cfg.llm.auto_compact_threshold_pct = 0;
    cfg.llm.context_keep_last_messages = 1;
    // A fixed window so `resolve_context_window` never probes the
    // mock upstream (which has no `/api/show` route).
    cfg.llm.model_context_lengths =
        std::collections::BTreeMap::from([("llama3.1".to_string(), 8192u64)]);

    let llm_client =
        nagent_server::llm::LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    // `build_registry` installs process-wide IMAP/SMTP impl slots that
    // panic on a second call, so share one registry across the tests
    // in this binary (the tests/skills_llm_e2e.rs pattern).
    static REGISTRY: OnceLock<nagent_server::agents::AgentRegistry> = OnceLock::new();
    let registry = REGISTRY
        .get_or_init(|| {
            nagent_server::agents::build_registry(
                &cfg.agents.clone(),
                None,
                None,
                None,
                Some(Arc::clone(&todo_store)),
            )
        })
        .clone();
    let router = Arc::new(ToolsRouter::from_registry(&registry));
    let state = builder
        .with_auth(store.clone())
        .with_llm(llm_client)
        .with_agents(registry)
        .with_tools_router(router)
        // The SAME store the registry's `todo_write` agent holds —
        // the tool loop's compaction re-injection must observe the
        // agent's writes.
        .with_todo_store(Arc::clone(&todo_store))
        .build();

    let app = nagent_server::http::build_router(state);
    (
        Harness {
            app,
            bearer: format!("Bearer {token_a}"),
            user,
            session: Uuid::new_v4(),
            todo_store: Arc::clone(&todo_store),
            captured,
        },
        Peers {
            user: user_b,
            session: Uuid::new_v4(),
            bearer: format!("Bearer {token_b}"),
        },
    )
}

async fn post_chat(
    h: &Harness,
    bearer: &str,
    session: Uuid,
    messages: serde_json::Value,
) -> (StatusCode, String) {
    let body = serde_json::json!({
        "model": "llama3.1",
        "messages": messages,
        "stream": true,
    });
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("host", "example.com")
                .header(header::AUTHORIZATION, bearer)
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-Chat-Session-Id", session.to_string())
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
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

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body.get("tools")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(serde_json::Value::as_str)
                })
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn is_stream(body: &serde_json::Value) -> bool {
    body.get("stream")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn todo_write_full_flow_and_cross_user_isolation() {
    // One boot for both scenarios: `build_registry` installs
    // process-wide IMAP/SMTP slots that panic on a second call, so the
    // binary shares a single registry (and its `TodoStore`) across the
    // tests — running the two scenarios sequentially in one test keeps
    // the store consistent.
    let (h, peers) = boot("todo_e2e_main").await;
    let user_a = h.user;

    // ---- Scenario 1: A writes a list through the product API. ----
    let (status, sse) = post_chat(
        &h,
        &h.bearer,
        h.session,
        serde_json::json!([
            { "role": "user", "content": "Please create a todo plan for this refactor task." }
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stream failed: {sse}");

    // The tool result echoed through the SSE stream: the full list +
    // the progress line.
    for needle in ["alpha-step", "beta-step", "gamma-step", "1/3 completed"] {
        assert!(
            sse.contains(needle),
            "the tool result must carry `{needle}`; was: {sse}"
        );
    }

    let captured = h.captured.lock().await;
    // The compaction summarizer ran between the tool round and the
    // final round (the proactive funnel, threshold 0).
    assert!(
        captured.iter().any(|v| !is_stream(v)),
        "the proactive compaction must have called the summarizer"
    );
    // Streaming calls: round 0 (the `todo_write` call), round 1 (a
    // second tool call — the turn must span three rounds so the
    // between-rounds compaction is observable), round 2 (the compacted
    // continuation).
    let streams: Vec<&serde_json::Value> = captured.iter().filter(|v| is_stream(v)).collect();
    assert!(
        streams.len() >= 3,
        "expected 3 streaming rounds; captured: {captured:?}"
    );

    // Round 0 ships the discovery surface only (plan 1791317253718 —
    // every non-pinned tool is discovered through `search_tools` on
    // the first round); `todo_write` joins from round 1 on.
    let round0 = tool_names(streams[0]);
    assert!(
        round0.contains(&"search_tools".to_string()),
        "round 0 must ship the discovery surface; was: {round0:?}"
    );

    // Round 1: `todo_write` is back in the server-declared `tools=[]`
    // (BM25 pre-select on the todo/plan-y message + the
    // `DiscoveredTools` set + the `tool_calls[]` history names all
    // converge on the same schema — the schema-cache trap regression
    // net).
    let round1 = tool_names(streams[1]);
    assert!(
        round1.contains(&"todo_write".to_string()),
        "round 1 tools must contain todo_write (discovered/history/BM25); was: {round1:?}"
    );

    // Round 2: the compacted request carries the summary with the
    // `<todo_list>` block appended (the proactive funnel ran between
    // the two tool rounds).
    let round2_body = streams[2].to_string();
    assert!(
        round2_body.contains("SUMMARY-OF-EARLIER-TURNS"),
        "the round-2 request must carry the compaction summary; was: {round2_body}"
    );
    // The marker's quotes are re-escaped by `to_string()`, so match
    // the unquoted prefix (the unit tests pin the exact block shape).
    assert!(
        round2_body.contains("<todo_list"),
        "the compacted request must re-inject the todo block; was: {round2_body}"
    );
    for needle in ["beta-step", "Progress: 1/3 completed"] {
        assert!(
            round2_body.contains(needle),
            "the re-injected block must carry `{needle}`; was: {round2_body}"
        );
    }
    let round2 = tool_names(streams[2]);
    assert!(
        round2.contains(&"todo_write".to_string()),
        "round 2 tools must still contain todo_write; was: {round2:?}"
    );
    drop(captured);

    // The store holds the list under the authenticated (user, session)
    // key.
    let stored = h
        .todo_store
        .read(user_a, h.session)
        .expect("the list is stored under the caller's key");
    assert_eq!(stored.items.len(), 3);
    assert_eq!(stored.items[0].content, "alpha-step");
    assert_eq!(stored.items[1].status.as_str(), "in_progress");

    // Snapshot the captured count: everything after this point belongs
    // to B (A's own compacted round legitimately carries A's items in
    // its re-injected block — the leak check below must not flag it).
    let after_a = h.captured.lock().await.len();

    // ---- Scenario 2: cross-user isolation. ----
    // User B runs three turns: B's own session twice (the second one
    // triggers the pre-send shrink — 3 units > keep_last 1), then a
    // replay of A's session header. None of B's requests may carry
    // A's items or any todo block (B never wrote a list), and B must
    // not clobber A's row.
    for (messages, header_session) in [
        (
            serde_json::json!([
                { "role": "user", "content": "hello there" }
            ]),
            peers.session,
        ),
        (
            serde_json::json!([
                { "role": "user", "content": "hello there" },
                { "role": "assistant", "content": "all done" },
                { "role": "user", "content": "one more thing" }
            ]),
            peers.session,
        ),
        (
            serde_json::json!([
                { "role": "user", "content": "hello there" },
                { "role": "assistant", "content": "all done" },
                { "role": "user", "content": "replaying your header" }
            ]),
            h.session,
        ),
    ] {
        let (status, _sse) = post_chat(&h, &peers.bearer, header_session, messages).await;
        assert_eq!(status, StatusCode::OK);
    }

    let captured = h.captured.lock().await;
    let b_requests = &captured[after_a..];
    assert!(
        !b_requests.is_empty(),
        "B's turns must have reached the upstream"
    );
    for req in b_requests {
        let text = req.to_string();
        for needle in ["alpha-step", "beta-step", "gamma-step"] {
            assert!(
                !text.contains(needle),
                "user A's todo list leaked into B's request; was: {text}"
            );
        }
        // B's shrunk requests carry no todo block at all (B has no
        // list, and replaying A's header keys on (B, A's session) —
        // still empty).
        assert!(
            !text.contains("<todo_list"),
            "B has no todo list, so no block may be injected; was: {text}"
        );
    }
    drop(captured);

    // A's list survived B's turn untouched; B created no entry, not
    // even under the replayed header.
    let stored = h.todo_store.read(user_a, h.session).expect("A's list");
    assert_eq!(stored.items.len(), 3);
    assert!(h.todo_store.read(peers.user, peers.session).is_none());
    assert!(
        h.todo_store.read(peers.user, h.session).is_none(),
        "B replaying A's session header must not reach (or create) A's list"
    );
}
