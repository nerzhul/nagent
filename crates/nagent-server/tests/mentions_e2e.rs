//! End-to-end tests for the H2 @-mention context injection stage
//!
//! The mock upstream records the request body the proxy forwards, so
//! the tests assert on the injected `<user-mentions>` block:
//!
//! 1. A message without mentions is forwarded unchanged (no block).
//! 2. `@file:` without an attached sandbox injects the block with an
//!    error note — the turn still completes.
//! 3. `@file:` with an attached sandbox injects the file content
//!    inside the fence.
//! 4. `@url:` pointing at a loopback host is rejected by the SSRF
//!    pre-flight — error note, turn still completes.
//!
//! No network beyond the mock upstream and the loopback server under
//! test; no credential (AGENTS.md §6).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::{get, post};
use nagent_server::config::{LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use serde_json::{Value, json};
use tokio::net::TcpListener;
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
    url: String,
    bearer: String,
    base_dir: std::path::PathBuf,
    captured: Arc<Mutex<Vec<String>>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

/// Spawn a mock upstream that records every forwarded request body
/// and replies with a minimal single-chunk SSE stream.
async fn spawn_mock_upstream(captured: Arc<Mutex<Vec<String>>>) -> String {
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post({
                let captured = Arc::clone(&captured);
                move |body: axum::body::Bytes| {
                    let captured = Arc::clone(&captured);
                    async move {
                        captured
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&body).into_owned());
                        let sse = concat!(
                            "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\
                             \"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\
                             \"finish_reason\":\"stop\"}]}\n\n",
                            "data: [DONE]\n\n",
                        );
                        (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/event-stream"),
                            )],
                            sse,
                        )
                    }
                }
            }),
        )
        .route(
            "/v1/models",
            get(|| async {
                let body = r#"{"object":"list","data":[{"id":"llama3.1","object":"model"}]}"#;
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    body,
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn boot() -> Harness {
    let store = temp_store("mentions_e2e").await;
    let user = store
        .admin()
        .users
        .create("mentions@example.com", "M", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("session");
    let bearer = format!("Bearer {}", session.plaintext_token.clone().expect("token"));

    let base_dir = std::env::temp_dir().join(format!("nagent-mentions-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).expect("base_dir");

    let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let upstream = spawn_mock_upstream(Arc::clone(&captured)).await;

    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
        request_timeout: Duration::from_secs(30),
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
    };
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone())).expect("LlmClient::new");

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:mentions_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
        cfg.llm = llm_cfg;
    }
    let state = builder
        .with_auth(store.clone())
        .with_llm(llm_client)
        .with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
            store.admin().chat_sessions.clone(),
        ))
        .build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    Harness {
        url,
        bearer,
        base_dir,
        captured,
    }
}

/// POST a chat turn; returns the response status and drains the
/// captured upstream bodies taken since `before`.
async fn chat_turn(h: &Harness, text: &str, sandbox: Option<Uuid>) -> StatusCode {
    let client = reqwest::Client::new();
    let mut body = json!({
        "messages": [{ "role": "user", "content": text }],
        "stream": true,
    });
    if let Some(id) = sandbox {
        body["sandbox"] = json!(id.to_string());
    }
    let before = h.captured.lock().unwrap().len();
    let resp = client
        .post(format!("{}/v1/chat/completions", h.url))
        .header(header::AUTHORIZATION, &h.bearer)
        .json(&body)
        .send()
        .await
        .expect("chat request");
    let status = resp.status();
    let _ = resp.text().await.unwrap_or_default();
    let captured = h.captured.lock().unwrap();
    assert!(
        captured.len() > before,
        "the mock upstream should have received the forwarded body"
    );
    status
}

/// The last body the mock upstream received, parsed as JSON.
fn last_upstream_body(h: &Harness) -> Value {
    let captured = h.captured.lock().unwrap();
    let raw = captured.last().expect("a captured body").clone();
    serde_json::from_str(&raw).expect("the captured body is JSON")
}

/// All system-message contents of the last forwarded body.
fn system_blocks(h: &Harness) -> Vec<String> {
    let body = last_upstream_body(h);
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|m| m["role"].as_str() == Some("system"))
        .filter_map(|m| m["content"].as_str().map(str::to_string))
        .collect()
}

async fn create_sandbox(h: &Harness, name: &str) -> (Uuid, std::path::PathBuf) {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/api/sandboxes", h.url))
        .header(header::AUTHORIZATION, &h.bearer)
        .json(&json!({ "name": name }))
        .send()
        .await
        .expect("create sandbox");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = resp.json().await.expect("json body");
    let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let root = h.base_dir.join(body["root"].as_str().expect("root"));
    (id, root)
}

#[tokio::test]
async fn no_mentions_forward_unchanged() {
    let h = boot().await;
    let status = chat_turn(&h, "hello world", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !system_blocks(&h)
            .iter()
            .any(|b| b.contains("<user-mentions>")),
        "a message without mentions must not inject a block"
    );
}

#[tokio::test]
async fn file_mention_without_sandbox_is_an_error_note() {
    let h = boot().await;
    let status = chat_turn(&h, "explain @file:src/main.rs", None).await;
    assert_eq!(status, StatusCode::OK);
    let blocks = system_blocks(&h);
    let block = blocks
        .iter()
        .find(|b| b.contains("<user-mentions>"))
        .expect("the mentions block is injected");
    assert!(block.contains("<mention kind=\"file\" ref=\"src/main.rs\">"));
    assert!(block.contains("error=\""));
    assert!(block.contains("attached sandbox"));
    assert!(block.ends_with("</user-mentions>") || block.contains("</user-mentions>"));
    // The user message keeps its token (transparency).
    let body = last_upstream_body(&h);
    let user_text = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"].as_str() == Some("user"))
        .and_then(|m| m["content"].as_str())
        .unwrap();
    assert!(user_text.contains("@file:src/main.rs"));
}

#[tokio::test]
async fn file_mention_with_sandbox_injects_content() {
    let h = boot().await;
    let (sandbox_id, root) = create_sandbox(&h, "mentions").await;
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() { println!(\"hi\"); }").unwrap();

    let status = chat_turn(&h, "review @file:src/main.rs", Some(sandbox_id)).await;
    assert_eq!(status, StatusCode::OK);
    let blocks = system_blocks(&h);
    let block = blocks
        .iter()
        .find(|b| b.contains("<user-mentions>"))
        .expect("the mentions block is injected");
    assert!(block.contains("<mention kind=\"file\" ref=\"src/main.rs\">"));
    assert!(block.contains("fn main()"));
    assert!(!block.contains("error="));
}

#[tokio::test]
async fn url_mention_loopback_is_blocked_by_ssrf_preflight() {
    let h = boot().await;
    let status = chat_turn(&h, "read @url:http://127.0.0.1:9/secret", None).await;
    assert_eq!(status, StatusCode::OK);
    let blocks = system_blocks(&h);
    let block = blocks
        .iter()
        .find(|b| b.contains("<user-mentions>"))
        .expect("the mentions block is injected");
    assert!(block.contains("<mention kind=\"url\""));
    assert!(block.contains("error=\""));
}

#[tokio::test]
async fn diff_mention_without_sandbox_is_an_error_note() {
    let h = boot().await;
    let status = chat_turn(&h, "check @diff", None).await;
    assert_eq!(status, StatusCode::OK);
    let blocks = system_blocks(&h);
    let block = blocks
        .iter()
        .find(|b| b.contains("<user-mentions>"))
        .expect("the mentions block is injected");
    assert!(block.contains("<mention kind=\"diff\">"));
    assert!(block.contains("error=\""));
}

/// The session's persisted sandbox binding is the durable intent: a
/// chat turn WITHOUT a `body.sandbox` pin but WITH the
/// `X-Chat-Session-Id` header still attaches the bound sandbox. This
/// is the fix for the "first turn runs outside the sandbox" race — the
/// client's per-request state is ephemeral (a stale tab, or a send
/// racing the attach PATCH), and the proxy must not silently drop the
/// sandbox the session is bound to.
#[tokio::test]
async fn session_binding_attaches_the_sandbox_without_a_body_pin() {
    let h = boot().await;
    let client = reqwest::Client::new();

    // Mint a chat session and attach a sandbox through the durable
    // route (`PATCH /v1/chat/session/{sid}`).
    let resp = client
        .post(format!("{}/v1/chat/session", h.url))
        .header(header::AUTHORIZATION, &h.bearer)
        .send()
        .await
        .expect("mint chat session");
    assert_eq!(resp.status(), StatusCode::OK);
    let minted: Value = resp.json().await.expect("mint body");
    let sid = Uuid::parse_str(minted["id"].as_str().expect("minted id")).expect("minted uuid");

    let (sb_id, root) = create_sandbox(&h, "binding").await;
    let resp = client
        .patch(format!("{}/v1/chat/session/{sid}", h.url))
        .header(header::AUTHORIZATION, &h.bearer)
        .json(&json!({ "sandbox": sb_id.to_string() }))
        .send()
        .await
        .expect("attach sandbox");
    assert_eq!(resp.status(), StatusCode::OK, "attach must succeed");

    // A turn without `body.sandbox` but with the session header: the
    // fallback attaches the bound sandbox.
    let before = h.captured.lock().unwrap().len();
    let resp = client
        .post(format!("{}/v1/chat/completions", h.url))
        .header(header::AUTHORIZATION, &h.bearer)
        .header("X-Chat-Session-Id", sid.to_string())
        .json(&json!({
            "messages": [{ "role": "user", "content": "hello" }],
            "stream": true,
        }))
        .send()
        .await
        .expect("chat turn");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(h.captured.lock().unwrap().len() > before);

    let root_str = root.to_string_lossy().into_owned();
    let blocks = system_blocks(&h);
    assert!(
        blocks.iter().any(|b| b.contains("Active dev sandbox:")),
        "the session binding must attach the sandbox hint without a body pin; blocks: {blocks:?}"
    );
    assert!(
        !blocks.iter().any(|b| b.contains(&root_str)),
        "the sandbox hint must not leak the absolute root; blocks: {blocks:?}"
    );
}
