//! End-to-end tests for the LLM proxy.
//!
//! ## What this test asserts
//!
//! 1. `POST /v1/chat/completions` forwards SSE chunks verbatim, in
//!    order, with the correct content type.
//! 2. `Authorization: Bearer <key>` is forwarded when
//!    `OLLAMA_API_KEY` is set.
//! 3. `Authorization` is **not** forwarded when `OLLAMA_API_KEY` is
//!    unset (the server never injects one).
//! 4. Non-2xx upstream surfaces the original status to the client.
//! 5. `LLM_ENABLED=false` returns 404 on both `/v1/*` routes.

use std::sync::{Arc, Once};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::{get, post};
use nagent_server::config::{LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::testing::app_state;
use serde_json::Value;
use tokio::net::TcpListener;

/// Spawn a mock upstream that records the incoming request and
/// returns a configurable SSE body. Returns the bound address.
async fn spawn_mock_upstream(
    body: String,
    on_request: Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
) -> String {
    // The closure must be `Clone` for axum's `Handler` bound, so any
    // state the handler needs lives behind `Arc` and is rebuilt per
    // request. The body string is `Clone`, which makes this simple.
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post({
                let on_request = Arc::clone(&on_request);
                let body = body.clone();
                move |headers: axum::http::HeaderMap, _body: axum::body::Bytes| {
                    let on_request = Arc::clone(&on_request);
                    let body = body.clone();
                    async move {
                        *on_request.lock().await = Some(headers);
                        (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/event-stream"),
                            )],
                            body,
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

async fn start_test_server_with_llm(
    upstream_url: String,
    api_key: Option<String>,
) -> (
    String,
    Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
) {
    start_test_server_with_llm_and_system_prompt(upstream_url, api_key, None).await
}

async fn start_test_server_with_llm_and_system_prompt(
    upstream_url: String,
    api_key: Option<String>,
    system_prompt: Option<String>,
) -> (
    String,
    Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
) {
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
        request_timeout: Duration::from_secs(120),
        cors_allow_origins: vec![],
        system_prompt,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");

    let on_request = Arc::new(tokio::sync::Mutex::new(None));

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    // Keep tx alive for the duration of the test.
    std::mem::forget(tx);

    (url, on_request)
}

async fn start_test_server_disabled() -> String {
    let state = app_state().build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    url
}

fn sse_body(events: &[&str]) -> String {
    let mut body = String::new();
    for e in events {
        body.push_str(&format!("data: {e}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    body
}

fn compose_events() -> Vec<&'static str> {
    vec![
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hello"},"finish_reason":null}]}"#,
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":" world"},"finish_reason":null}]}"#,
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_sse_chunks_verbatim() {
    let events = compose_events();
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&events), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "text/event-stream"
    );
    assert_eq!(
        resp.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );

    let body = resp.text().await.expect("body");
    let upstream_frames: String = body
        .split("\n\n")
        .filter(|frame| {
            !frame.starts_with("event: context_usage")
                && !frame.starts_with("event: context_compacted")
                && !frame.starts_with("event: round")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let expected = sse_body(&events);
    assert_eq!(
        upstream_frames.trim_end_matches('\n'),
        expected.trim_end_matches('\n'),
        "upstream frames must be forwarded verbatim (server-synthesised \
         events are additive and filtered out here)"
    );

    let captured_headers = captured.lock().await.take().expect("captured headers");
    let upstream_ct = captured_headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        upstream_ct.starts_with("application/json"),
        "upstream should see Content-Type: application/json, got `{upstream_ct}`"
    );

    assert!(
        captured_headers.get(header::AUTHORIZATION).is_none(),
        "proxy must not inject an Authorization header when OLLAMA_API_KEY is unset"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_bearer_when_key_set() {
    let events = compose_events();
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&events), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm(upstream_url, Some("secret-token".into())).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured_headers = captured.lock().await.take().expect("captured headers");
    let auth = captured_headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_eq!(auth, "Bearer secret-token");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_non_2xx_is_surfaced_verbatim() {
    // Mock upstream that always 404s with a JSON error body. The
    // shape is intentionally NOT the Ollama / OpenAI
    // model-not-found envelope, so the detector should leave it
    // alone and the proxy passes the body through verbatim.
    let app = Router::new().route(
        "/v1/chat/completions",
        post(
            |_headers: axum::http::HeaderMap, _body: axum::body::Bytes| async {
                (
                    StatusCode::NOT_FOUND,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    r#"{"error":"model not found"}"#,
                )
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let upstream_url = format!("http://{addr}");
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = resp.text().await.expect("body");
    assert!(
        body.contains("model not found"),
        "upstream error body must be forwarded, got: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_not_found_response_includes_available_models() {
    // Mock upstream that:
    // - 404s /v1/chat/completions with the Ollama-style
    // model-not-found envelope
    // - 200s /v1/models with a list of available model ids
    // The proxy should reshape the 404 into the friendly form with
    // `error.type == "model_not_found"`, `error.param == <name>` and
    // `error.available == [...]`.
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |_headers: axum::http::HeaderMap, _body: axum::body::Bytes| async {
                    (
                        StatusCode::NOT_FOUND,
                        [(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/json"),
                        )],
                        r#"{"error":{"message":"model 'llama3.1' not found","type":"not_found_error","param":null,"code":null}}"#,
                    )
                },
            ),
        )
        .route(
            "/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    r#"{"object":"list","data":[{"id":"qwen2.5:14b"},{"id":"deepseek-r1:14b"}]}"#,
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let upstream_url = format!("http://{addr}");
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: Value = resp.json().await.expect("json body");
    let err = body.get("error").expect("error envelope");
    assert_eq!(
        err.get("type").and_then(|v| v.as_str()),
        Some("model_not_found"),
        "friendly type missing, got: {err}"
    );
    assert_eq!(
        err.get("param").and_then(|v| v.as_str()),
        Some("llama3.1"),
        "offending model name must round-trip"
    );
    let available = err
        .get("available")
        .and_then(|v| v.as_array())
        .expect("available array");
    let ids: Vec<&str> = available.iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(ids, vec!["qwen2.5:14b", "deepseek-r1:14b"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_non_streaming_request() {
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":false}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_returns_404_on_v1_routes() {
    let url = start_test_server_disabled().await;

    let chat = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .body("{}")
        .send()
        .await
        .expect("post chat");
    assert_eq!(chat.status(), StatusCode::NOT_FOUND);

    let models = reqwest::get(format!("{url}/v1/models"))
        .await
        .expect("get models");
    assert_eq!(models.status(), StatusCode::NOT_FOUND);
}

async fn spawn_capturing_upstream(
    body: String,
) -> (
    String,
    Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
    Arc<tokio::sync::Mutex<Option<serde_json::Value>>>,
) {
    let on_request = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let on_body = Arc::new(tokio::sync::Mutex::new(None::<serde_json::Value>));

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post({
                let on_request = Arc::clone(&on_request);
                let on_body = Arc::clone(&on_body);
                let body = body.clone();
                move |headers: axum::http::HeaderMap, req_body: axum::body::Bytes| {
                    let on_request = Arc::clone(&on_request);
                    let on_body = Arc::clone(&on_body);
                    let body = body.clone();
                    async move {
                        *on_request.lock().await = Some(headers);
                        *on_body.lock().await =
                            Some(serde_json::from_slice(&req_body).unwrap_or(Value::Null));
                        (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/event-stream"),
                            )],
                            body,
                        )
                    }
                }
            }),
        )
        .route(
            "/v1/messages",
            post({
                let on_request = Arc::clone(&on_request);
                let on_body = Arc::clone(&on_body);
                let body = body.clone();
                move |headers: axum::http::HeaderMap, req_body: axum::body::Bytes| {
                    let on_request = Arc::clone(&on_request);
                    let on_body = Arc::clone(&on_body);
                    let body = body.clone();
                    async move {
                        *on_request.lock().await = Some(headers);
                        *on_body.lock().await =
                            Some(serde_json::from_slice(&req_body).unwrap_or(Value::Null));
                        (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/event-stream"),
                            )],
                            body,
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
    (format!("http://{addr}"), on_request, on_body)
}

const SERVER_PROMPT: &str = "You are a strict, concise assistant.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_prepends_default_system_prompt_when_configured() {
    let (_upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm_and_system_prompt(
        _upstream_url,
        None,
        Some(SERVER_PROMPT.into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let messages = captured["messages"]
        .as_array()
        .expect("upstream received a `messages` array");
    assert_eq!(
        messages.len(),
        2,
        "admin system prompt + client user message, got: {captured}"
    );
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], SERVER_PROMPT);
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[1]["content"], "hi");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_is_passthrough_when_system_prompt_unset() {
    // Backwards-compatibility guard: when the admin has not set
    // `LLM_SYSTEM_PROMPT` (and the field defaults to `None`), the
    // proxy must inject nothing. Without this assertion a future
    // regression could silently start adding a default system message
    // and break every deployment that relies on the passthrough.
    let (_upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) =
        start_test_server_with_llm_and_system_prompt(_upstream_url, None, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let messages = captured["messages"]
        .as_array()
        .expect("upstream received a `messages` array");
    assert_eq!(
        messages.len(),
        1,
        "no admin prompt → only the client message, got: {captured}"
    );
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "hi");
}

async fn start_test_server_with_llm_ollama_predict(
    upstream_url: String,
    ollama_num_predict: Option<u32>,
) -> (String, Arc<tokio::sync::Mutex<Option<Value>>>) {
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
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
        ollama_num_predict,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);

    let on_body = Arc::new(tokio::sync::Mutex::new(None));
    (url, on_body)
}

async fn start_test_server_with_llm_ollama_ctx(
    upstream_url: String,
    ollama_num_ctx: Option<u32>,
) -> (String, Arc<tokio::sync::Mutex<Option<Value>>>) {
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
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
        ollama_num_ctx,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);

    let on_body = Arc::new(tokio::sync::Mutex::new(None));
    (url, on_body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_injects_ollama_num_predict_into_options_when_configured() {
    // The `LLM_OLLAMA_NUM_PREDICT` knob is opt-in: when set, the
    // proxy must merge `options.num_predict` into the upstream
    // body so reasoning models get a per-response generation
    // budget that lets them finish a reasoning + tool-call round
    // in one upstream request.
    let (upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm_ollama_predict(upstream_url, Some(2048)).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let options = captured["options"]
        .as_object()
        .expect("upstream received `options` object");
    assert_eq!(
        options["num_predict"].as_u64(),
        Some(2048),
        "expected `options.num_predict = 2048`, got: {captured}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_does_not_inject_ollama_num_predict_when_unset() {
    // Backwards-compatibility guard: when the admin has not set
    // `LLM_OLLAMA_NUM_PREDICT` (and the field defaults to
    // `None`), the proxy must NOT inject `options.num_predict` so
    // the upstream keeps its own default (e.g. Ollama's 128
    // tokens). Without this assertion a future regression could
    // silently start setting `num_predict` and break every
    // deployment that relies on the upstream default.
    let (upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm_ollama_predict(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let injected = captured
        .get("options")
        .and_then(|o| o.get("num_predict"))
        .and_then(|v| v.as_u64());
    assert!(
        injected.is_none(),
        "expected no `options.num_predict` when knob is unset, got: {captured}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_injects_ollama_num_ctx_into_options_when_configured() {
    // The `LLM_OLLAMA_NUM_CTX` knob is opt-in: when set, the
    // proxy must merge `options.num_ctx` into the upstream body
    // so reasoning models see a context window large enough to
    // finish a reasoning + tool-call round in one upstream
    // request. Without a large enough `num_ctx` the Ollama
    // default of 2048 tokens cuts the model off mid-thought and
    // trips the `llm_max_auto_continues` heuristic.
    let (upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm_ollama_ctx(upstream_url, Some(32768)).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let options = captured["options"]
        .as_object()
        .expect("upstream received `options` object");
    assert_eq!(
        options["num_ctx"].as_u64(),
        Some(32768),
        "expected `options.num_ctx = 32768`, got: {captured}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_does_not_inject_ollama_num_ctx_when_unset() {
    // Backwards-compatibility guard: when the admin has not set
    // `LLM_OLLAMA_NUM_CTX` (and the field defaults to `None`),
    // the proxy must NOT inject `options.num_ctx` so the upstream
    // keeps its own default (e.g. a Modelfile `PARAMETER num_ctx
    // 32768`, or `OLLAMA_CONTEXT_LENGTH`). Without this assertion
    // a future regression could silently start setting `num_ctx`
    // and break every deployment that already pins it upstream.
    let (upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm_ollama_ctx(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"llama3.1"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let injected = captured
        .get("options")
        .and_then(|o| o.get("num_ctx"))
        .and_then(|v| v.as_u64());
    assert!(
        injected.is_none(),
        "expected no `options.num_ctx` when knob is unset, got: {captured}"
    );
}

async fn start_test_server_with_llm_auth(
    upstream_url: String,
    auth_mode: nagent_server::config::LlmAuthMode,
    inbound_auth_key: Option<String>,
) -> (
    String,
    Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
) {
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key,
        auth_mode,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");
    let on_request = Arc::new(tokio::sync::Mutex::new(None));

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    (url, on_request)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_mode_rejects_request_without_auth_header() {
    // `LLM_AUTH_MODE=bearer` + `LLM_API_KEY=…` → every `/v1/*` request
    // without the matching `Authorization: Bearer …` header is rejected
    // with `401 Unauthorized`. The upstream must never see the
    // request, which is what we're guarding against (P0 of the
    // security plan: LAN attacker driving the local LLM).
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Bearer,
        Some("swordfish".into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "missing Authorization header must produce 401"
    );
    assert_eq!(
        resp.headers()
            .get(header::WWW_AUTHENTICATE)
            .map(|v| v.to_str().unwrap().to_string()),
        Some("Bearer realm=\"nagent-llm-proxy\"".to_string()),
        "401 must include a WWW-Authenticate hint"
    );

    // The upstream must not have been contacted at all. The captured
    // header map stays `None` after a successful handler hit because
    // the spawn_mock_upstream helper only writes it from the inner
    // closure that runs when the upstream is hit. Asserting on that
    // gives us a stronger guarantee than a `is_success` check on the
    // upstream (we don't have one).
    assert!(
        captured.lock().await.is_none(),
        "upstream must never be contacted when auth fails"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_mode_rejects_wrong_key() {
    // Defence against a typo: a valid `Authorization: Bearer`
    // header with the wrong key must also be rejected. The check is
    // done in constant time so the comparison itself does not leak
    // the expected key length; this test guards the surface, the
    // constant-time property is exercised by the unit test in
    // `lib.rs`.
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Bearer,
        Some("swordfish".into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "Bearer wrong-key")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "wrong bearer key must produce 401"
    );
    assert!(captured.lock().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_mode_accepts_matching_key() {
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Bearer,
        Some("swordfish".into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "Bearer swordfish")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured_headers = captured.lock().await.take().expect("upstream was hit");
    assert!(
        captured_headers.get(header::AUTHORIZATION).is_none(),
        "the server-side outbound api_key is unset, so no Authorization \
         must reach the upstream. The inbound auth gate and the \
         outbound api_key are independent knobs."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_mode_ignores_inbound_auth_header() {
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Forward,
        // Set the key too so we know the gate is the mode, not the
        // absence of the key.
        Some("swordfish".into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "forward mode must let unauthenticated requests through"
    );
    let _ = resp.bytes().await;
    let captured_headers = captured.lock().await.take().expect("upstream was hit");
    assert!(captured_headers.get(header::AUTHORIZATION).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_mode_is_noop_without_key() {
    // Misconfiguration guard: if the operator enabled `bearer` mode
    // but forgot to set the key, the server logs a warning at boot
    // (see `main.rs`) and lets every request through here so a
    // misconfigured deployment still functions. The alternative
    // (refuse all traffic) would brick the server until the config
    // is fixed.
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Bearer,
        None,
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "bearer mode without a key must fall open (warning logged separately)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_mode_accepts_lowercase_scheme() {
    // RFC 7235 says the auth scheme is case-insensitive. Both
    // `Bearer …` and `bearer …` must work so a curl user can hand-
    // type either form.
    let captured = Arc::new(tokio::sync::Mutex::new(None::<axum::http::HeaderMap>));
    let upstream_url = spawn_mock_upstream(sse_body(&["ok"]), Arc::clone(&captured)).await;
    let (url, _) = start_test_server_with_llm_auth(
        upstream_url,
        nagent_server::config::LlmAuthMode::Bearer,
        Some("swordfish".into()),
    )
    .await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::AUTHORIZATION, "bearer swordfish")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "lowercase 'bearer' scheme must be accepted"
    );
}

// Reasoning-capable models (qwen3.5 with reasoning on, DeepSeek-R1,
// o1/o3) can hit the upstream's per-request token cap before ever
// producing a visible `delta.content` answer — the upstream surfaces
// this as `finish_reason: "length"` with an empty content. The
// proxy's auto-continue heuristic appends a "please continue" user
// message and re-requests so the model can finish its thought, up
// to `llm_max_auto_continues` times. The contract is:
//
// - `llm_max_auto_continues = 0` (or reasoning-only truncation
//   fires N+1 times): the loop closes the stream with
//   `data: [DONE]`, no follow-up round, the reasoning text
//   already streamed stays visible in the chat UI's
//   `<details>` block, the user can ask for an explicit
//   continuation.
// - `llm_max_auto_continues > 0` and the upstream truncates: the
//   loop appends the "please continue" user message, opens a
//   fresh upstream connection, and forwards everything verbatim.
//   The chat UI accumulates the reasoning across all rounds in
//   the `<details>` block; once the model emits a visible
//   `delta.content` and ends with `finish_reason: "stop"`, the
//   loop closes with `[DONE]`.
// - `tool_calls` present → the tool-call branch takes over
//   (budgeted by `llm_max_tool_rounds`); auto-continue does
//   not fire on tool-call rounds.
//
// See `docs/llm-configuration.md` for the full contract and
// how to bump the upstream's `num_ctx` / `-c` so the auto-
// continue fallback rarely needs to fire in practice.

async fn spawn_always_truncates_upstream(
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured = Arc::clone(&captured);
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body)
                    .unwrap_or_else(|_| {
                        serde_json::json!({
                            "_raw": String::from_utf8_lossy(&body).to_string()
                        })
                    });
                captured.lock().await.push(parsed);
                let body = "event: message\n\
                     data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning\":\"thinking hard\"},\"finish_reason\":null}]}\n\n\
                     event: message\ndata: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n\
                     data: [DONE]\n\n";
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
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_loop_closes_on_truncation_when_auto_continues_disabled() {
    let captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let upstream_url = spawn_always_truncates_upstream(captured.clone()).await;
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"think about it"}],"stream":true,"model":"llama3.1"}"#,
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");

    assert!(
        body.contains("thinking hard"),
        "reasoning text from the round must reach the client; got: {body}"
    );
    assert!(
        body.contains("data: [DONE]"),
        "stream must end with [DONE] after the truncation; got: {body}"
    );
    assert!(
        !body.contains("event: error") && !body.contains("\"type\":\"error\""),
        "truncation must not surface an SSE error event; got: {body}"
    );
    let calls = captured.lock().await.clone();
    assert_eq!(
        calls.len(),
        1,
        "auto-continue disabled → exactly one upstream call; got {}",
        calls.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_loop_auto_continues_on_reasoning_truncation_until_visible_answer() {
    let captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let captured = Arc::clone(&captured);
            move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let captured = Arc::clone(&captured);
                async move {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_else(|_| {
                            serde_json::json!({
                                "_raw": String::from_utf8_lossy(&body).to_string()
                            })
                        });
                    let round = captured.lock().await.len();
                    captured.lock().await.push(parsed);
                    let body = if round == 0 {
                        "event: message\n\
                         data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":\
                         {\"role\":\"assistant\",\"reasoning\":\"thinking hard\"},\
                         \"finish_reason\":null}]}\n\n\
                         event: message\ndata: {\"id\":\"1\",\"choices\":[{\"index\":0,\
                         \"delta\":{},\"finish_reason\":\"length\"}]}\n\n\
                         data: [DONE]\n\n"
                            .to_string()
                    } else {
                        "event: message\n\
                         data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":\
                         {\"role\":\"assistant\",\"content\":\"Done.\"},\
                         \"finish_reason\":null}]}\n\n\
                         event: message\ndata: {\"id\":\"1\",\"choices\":[{\"index\":0,\
                         \"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n"
                            .to_string()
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
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let upstream_url = format!("http://{addr}");

    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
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
        llm_max_tool_rounds: 8,
        llm_max_auto_continues: 3,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"think about it"}],"stream":true,"model":"llama3.1"}"#,
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");

    assert!(
        body.contains("thinking hard"),
        "reasoning text from the truncated round must reach the client; got: {body}"
    );
    assert!(
        body.contains("Done."),
        "visible answer from the auto-continue round must reach the client; got: {body}"
    );
    assert!(
        body.contains("data: [DONE]"),
        "stream must end with [DONE] after the auto-continue; got: {body}"
    );
    assert!(
        !body.contains("event: error") && !body.contains("\"type\":\"error\""),
        "auto-continue within the cap must not surface an error; got: {body}"
    );

    let calls = captured.lock().await.clone();
    assert_eq!(
        calls.len(),
        2,
        "expected 1 original + 1 auto-continue = 2 rounds; got {}",
        calls.len()
    );
    let messages = calls[1]["messages"]
        .as_array()
        .expect("round-1 messages array");
    let last = messages.last().expect("messages non-empty");
    assert_eq!(
        last["role"], "user",
        "last message must be the auto-continue prompt"
    );
    let last_content = last["content"].as_str().unwrap_or("");
    assert!(
        last_content.contains("continue") || last_content.contains("finish"),
        "auto-continue user prompt must ask for a continuation; was `{last_content}`"
    );
    let second_last = &messages[messages.len() - 2];
    assert_eq!(second_last["role"], "assistant");
    assert!(
        second_last["content"].as_str().unwrap_or("").is_empty(),
        "assistant partial turn must carry no content (reasoning stays client-side)"
    );
}

// End-to-end test of the new discovery surface. The mock upstream
// pretends to be a tool-aware LLM that:
//   1. receives a request with the dynamic `tools=[]` (the test
//      asserts `search_tools` is present and `get_weather` is
//      pre-selected because the user message is weather-y);
//   2. emits a `search_tools` tool call so the proxy dispatches
//      it server-side (no upstream call for the dispatch);
//   3. then a second round calls `get_weather` by name, and the
//      proxy dispatches that one too.
//
// The test captures the upstream `tools=[]` on every round so
// the assertions can verify the discovered set stays live on
// round 2.

async fn spawn_tool_search_round_trip_upstream(
    captured_bodies: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
    first_call: Arc<Once>,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured_bodies = Arc::clone(&captured_bodies);
            let first_call = Arc::clone(&first_call);
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body)
                    .unwrap_or_else(|_| serde_json::json!({}));
                captured_bodies.lock().await.push(parsed.clone());

                let mut is_first = false;
                first_call.call_once(|| {
                    is_first = true;
                });
                let sse_body = if is_first {
                    "event: message\n\
                     data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"search_tools\",\"arguments\":\"{\\\"query\\\":\\\"weather\\\",\\\"top_k\\\":3}\"}}]},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                     data: [DONE]\n\n"
                } else {
                    "event: message\n\
                     data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_2\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"location\\\":\\\"Paris\\\"}\"}}]},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                     data: [DONE]\n\n"
                };
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    sse_body,
                )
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

async fn start_test_server_with_llm_and_agents(upstream_url: String) -> String {
    use nagent_agents::AgentConfigs;
    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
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
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    // Wire the agents crate's agent registry. At minimum we need
    // `search_tools` + `get_weather` + the
    // meta-agent. The full `AgentRegistry::from_config` walks
    // every per-feature descriptor; a slim build that compiles
    // without `all-agents` will produce an empty registry, and
    // the test will skip the assertions below. The test is
    // gated on the `all-agents` feature via the dev-dep in
    // `nagent-server`'s `Cargo.toml` so the registry is always
    // populated in CI.
    let cfgs = AgentConfigs::default();
    let pool = nagent_agents::egress::EgressPool::new();
    let registry = nagent_agents::AgentRegistry::from_config(&cfgs, true, &pool);
    let state = builder
        .with_llm(llm_client)
        .with_agents(registry.clone())
        .build();
    // The test asserts on the round-0 `tools=[]` shape, which
    // goes through `build_tools_for_round` in
    // `chat_completions`. With the router NOT wired on
    // `LlmState` (because the test builder does not run the
    // app's wiring helpers), the round-0 build returns just
    // `search_tools` (no pre-selection). The discovered-set
    // check on round 1 still works because the dispatch site
    // records `search_tools` into `DiscoveredTools` after the
    // server-side dispatch. For full router integration tests
    // we'd need a richer test harness that runs the app's
    // wiring helpers; this end-to-end test focuses on the
    // discoverable dispatch path, not on BM25 pre-selection.
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_search_round_trip() {
    let captured_bodies: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let first_call = Arc::new(Once::new());
    let upstream_url =
        spawn_tool_search_round_trip_upstream(captured_bodies.clone(), first_call).await;
    let url = start_test_server_with_llm_and_agents(upstream_url).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"What is the weather in Paris?"}],"stream":true,"model":"llama3.1"}"#,
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");
    assert!(
        body.contains("data: [DONE]"),
        "stream must end with [DONE]; got: {body}"
    );

    let bodies = captured_bodies.lock().await.clone();
    assert!(
        bodies.len() >= 2,
        "expected at least 2 upstream rounds (search_tools + get_weather), got {}",
        bodies.len()
    );

    let round0_body0 = bodies[0].clone();
    let round0_tools = round0_body0["tools"].as_array().unwrap_or_else(|| {
        panic!("upstream received no `tools` array on round 0; body[0] = {round0_body0}")
    });
    let round0_names: Vec<&str> = round0_tools
        .iter()
        .filter_map(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
        })
        .collect();
    assert!(
        round0_names.contains(&nagent_agents::SEARCH_TOOLS_NAME),
        "round 0 must include `search_tools` in tools=[]; got: {round0_names:?}"
    );

    if let Some(round1_messages) = bodies.get(1).and_then(|b| b["messages"].as_array()) {
        let saw_search_tools_call = round1_messages.iter().any(|m| {
            m.get("role").and_then(|r| r.as_str()) == Some("assistant")
                && m.get("tool_calls")
                    .and_then(|tc| tc.as_array())
                    .map(|tcs| {
                        tcs.iter().any(|tc| {
                            tc.get("function")
                                .and_then(|f| f.get("name"))
                                .and_then(|n| n.as_str())
                                == Some("search_tools")
                        })
                    })
                    .unwrap_or(false)
        });
        assert!(
            saw_search_tools_call,
            "round 1 messages must include an assistant tool_calls[] entry for `search_tools`"
        );
    }
    let sse_seen_weather_call = body.contains("\"name\":\"get_weather\"");
    assert!(
        sse_seen_weather_call,
        "SSE stream must surface the get_weather tool_call event; got: {body}"
    );
}

// `body.plan_mode` is server-side only: the proxy strips it, filters
// the round-0 `tools=[]` to the read-only set, injects the plan-mode
// system block, and the tool loop gates dispatch — a hallucinated
// write-tool call comes back as a tool error instead of mutating
// anything.

async fn spawn_plan_mode_upstream(
    captured_bodies: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
    first_call: Arc<Once>,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured_bodies = Arc::clone(&captured_bodies);
            let first_call = Arc::clone(&first_call);
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body)
                    .unwrap_or_else(|_| serde_json::json!({}));
                captured_bodies.lock().await.push(parsed.clone());
                let mut is_first = false;
                first_call.call_once(|| {
                    is_first = true;
                });
                let sse_body = if is_first {
                    // Round 1: hallucinate a WRITE tool call — the
                    // plan-mode gate must answer it with a tool error.
                    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"local_write_file\",\"arguments\":\"{\\\"path\\\":\\\"x.txt\\\",\\\"content\\\":\\\"y\\\"}\"}}]},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                     data: [DONE]\n\n"
                } else {
                    "data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Plan: do X.\"},\"finish_reason\":null}]}\n\n\
                     data: {\"id\":\"2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                     data: [DONE]\n\n"
                };
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    sse_body,
                )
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_mode_filters_tools_and_gates_dispatch() {
    let captured_bodies: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let first_call = Arc::new(Once::new());
    let upstream_url = spawn_plan_mode_upstream(captured_bodies.clone(), first_call).await;
    let url = start_test_server_with_llm_and_agents(upstream_url).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"Refactor the sandbox."}],"stream":true,"model":"llama3.1","plan_mode":true}"#,
        )
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");
    assert!(
        body.contains("data: [DONE]"),
        "stream must end with [DONE]; got: {body}"
    );

    let bodies = captured_bodies.lock().await.clone();
    assert!(
        bodies.len() >= 2,
        "expected 2 upstream rounds, got {}",
        bodies.len()
    );

    // The internal switch never reaches the upstream.
    assert!(
        bodies[0].get("plan_mode").is_none(),
        "`plan_mode` must be stripped before the upstream; body[0] = {}",
        bodies[0]
    );

    // Round 0 carries the read-only surface only.
    let round0_names: Vec<String> = bodies[0]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools array on round 0: {}", bodies[0]))
        .iter()
        .filter_map(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(str::to_string)
        })
        .collect();
    let readonly: &[&str] = &[
        "local_list_files",
        "local_read_file",
        "local_find",
        "local_grep",
        "web_fetch",
        "memory_recall",
        "memory_list",
    ];
    assert!(
        round0_names.iter().all(|n| readonly.contains(&n.as_str())),
        "round 0 tools must be read-only only; got: {round0_names:?}"
    );
    assert!(
        !round0_names.contains(&"search_tools".to_string()),
        "search_tools is not read-only; got: {round0_names:?}"
    );

    // The plan-mode system block reached the model.
    let saw_plan_block = bodies[0]["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter().any(|m| {
                m.get("role").and_then(|r| r.as_str()) == Some("system")
                    && m.get("content")
                        .and_then(|c| c.as_str())
                        .map(|c| c.contains("Plan mode is active"))
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    assert!(saw_plan_block, "round 0 must carry the plan-mode block");

    // Round 2 sees the tool error answering the hallucinated write call.
    let round2 = &bodies[1];
    let saw_gate_error = round2["messages"]
        .as_array()
        .map(|msgs| {
            msgs.iter().any(|m| {
                m.get("role").and_then(|r| r.as_str()) == Some("tool")
                    && m.get("content")
                        .and_then(|c| c.as_str())
                        .map(|c| c.contains("Plan mode is active"))
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    assert!(
        saw_gate_error,
        "round 2 must carry the plan-mode tool error; messages = {}",
        round2["messages"]
    );
    // And the write tool was never dispatched: no file side effects and
    // no get_weather-style success event for local_write_file.
    assert!(
        !body.contains("\"name\":\"local_write_file\",\"ok\":true"),
        "the write call must not be dispatched in plan mode; got: {body}"
    );
}

// `provider = "mistral"` must forward the body
// without the Ollama-native `options` object, with top-level
// `max_tokens`, with the `MISTRAL_API_KEY` bearer, and with a
// `nagent/<version>` User-Agent — while `provider = "ollama"` keeps
// today's `options.*` behaviour exactly (regression guard).

fn provider_test_cfg(upstream_url: String, provider: LlmProvider) -> LlmConfig {
    LlmConfig {
        enabled: true,
        provider,
        base_url: upstream_url,
        default_model: match provider {
            LlmProvider::Mistral => "mistral-small-latest".into(),
            _ => "llama3.1".into(),
        },
        visible_models: "\"all\"".into(),
        api_key: match provider {
            LlmProvider::Mistral => Some("sk-mistral-test".into()),
            _ => None,
        },
        inbound_auth_key: None,
        auth_mode: nagent_server::config::LlmAuthMode::Forward,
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
    }
}

async fn start_test_server_with_llm_cfg(llm_cfg: LlmConfig) -> String {
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let state = builder.with_llm(llm_client).build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    url
}

async fn post_chat_and_capture(
    chat_url: &str,
    on_request: Arc<tokio::sync::Mutex<Option<axum::http::HeaderMap>>>,
    on_body: Arc<tokio::sync::Mutex<Option<Value>>>,
) -> (axum::http::HeaderMap, Value) {
    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"messages":[{"role":"user","content":"hi"}],"stream":true,"model":"mistral-small-latest","options":{"num_predict":128,"seed":7}}"#,
        )
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;
    let headers = on_request
        .lock()
        .await
        .take()
        .expect("upstream must have received a request");
    let body = on_body
        .lock()
        .await
        .take()
        .expect("upstream must have captured a body");
    (headers, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_mistral_strips_options_sets_max_tokens_bearer_and_user_agent() {
    let (_up, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let mut cfg = provider_test_cfg(_up.clone(), LlmProvider::Mistral);
    cfg.max_tokens = Some(2048);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let (headers, body) = post_chat_and_capture(&chat_url, on_request, on_body).await;

    // The Ollama-native `options` object must NOT reach a hosted API.
    assert!(
        body.get("options").is_none(),
        "mistral provider must strip `options`, got: {body}"
    );
    assert_eq!(body["max_tokens"], Value::from(2048));
    assert_eq!(body["model"], "mistral-small-latest");
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(auth, "Bearer sk-mistral-test");
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ua.starts_with("nagent/"),
        "User-Agent must be nagent/<version>, got: {ua}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_mistral_ollama_num_predict_alias_becomes_max_tokens() {
    // One knob covers both families: on non-Ollama providers
    // `ollama_num_predict` is honoured as `max_tokens` when the
    // generic knob is unset.
    let (_up, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let mut cfg = provider_test_cfg(_up.clone(), LlmProvider::Mistral);
    cfg.ollama_num_predict = Some(1024);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let (_headers, body) = post_chat_and_capture(&chat_url, on_request, on_body).await;
    assert!(body.get("options").is_none(), "got: {body}");
    assert_eq!(body["max_tokens"], Value::from(1024));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_mistral_generic_max_tokens_wins_over_alias() {
    let (_up, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let mut cfg = provider_test_cfg(_up.clone(), LlmProvider::Mistral);
    cfg.max_tokens = Some(512);
    cfg.ollama_num_predict = Some(1024);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let (_headers, body) = post_chat_and_capture(&chat_url, on_request, on_body).await;
    assert_eq!(body["max_tokens"], Value::from(512));
    assert!(body.get("options").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn base_url_ending_in_v1_is_not_doubled() {
    // Regression: `provider = "mistral"` defaults `base_url` to
    // `https://api.mistral.ai/v1` — already versioned. The proxy must
    // not append a second `/v1` (the hosted API answers
    // `…/v1/v1/chat/completions` with 404 "no Route matched with those
    // values"). The mock serves `/v1/chat/completions` at its root,
    // so a `base_url` of `http://{addr}/v1` only works when the join
    // is correct; `post_chat_and_capture` asserts the 200 and that
    // the upstream actually received the request.
    let (_up, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let cfg = provider_test_cfg(format!("{_up}/v1"), LlmProvider::Mistral);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let (_headers, _body) = post_chat_and_capture(&chat_url, on_request, on_body).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_assistant_and_orphan_tool_history_entries_are_stripped() {
    // Mistral rejects an assistant message with neither content nor
    // tool_calls (HTTP 400 code 3240 "Assistant message must have either
    // content or tool_calls"), and a tool message whose tool_call_id has
    // no matching assistant tool call. The proxy must strip both before
    // forwarding, whatever the client sent.
    let (_up, _on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let cfg = provider_test_cfg(_up.clone(), LlmProvider::Mistral);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":""},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_datetime","arguments":"{}"}}]},{"role":"tool","tool_call_id":"call_1","content":"{}"},{"role":"tool","tool_call_id":"call_ghost","content":"{}"},{"role":"assistant","content":"done"}],"stream":true,"model":"mistral-small-latest"}"#)
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;
    let body = on_body
        .lock()
        .await
        .take()
        .expect("upstream must have captured a body");
    let msgs = body["messages"].as_array().expect("messages array");
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant"]);
    assert_eq!(msgs[2]["tool_call_id"], "call_1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_ollama_keeps_options_and_ignores_max_tokens() {
    // Regression guard: on `provider = "ollama"` the body shape is
    // unchanged from before the provider enum existed —
    // `options.num_predict` is injected, client `options` survive,
    // and the generic `max_tokens` knob is NOT forwarded (Ollama has
    // no such top-level field).
    let (_up, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let mut cfg = provider_test_cfg(_up.clone(), LlmProvider::Ollama);
    cfg.ollama_num_predict = Some(2048);
    cfg.max_tokens = Some(999);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let (_headers, body) = post_chat_and_capture(&chat_url, on_request, on_body).await;
    assert_eq!(body["options"]["num_predict"], Value::from(2048));
    assert_eq!(
        body["options"]["seed"],
        Value::from(7),
        "client-supplied options must survive on ollama"
    );
    assert!(
        body.get("max_tokens").is_none(),
        "max_tokens must not be forwarded on ollama, got: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_list_parses_mistral_shaped_catalog() {
    // Mistral's `/v1/models` returns the same `{object:"list",
    // data:[{id,…}]}` envelope as Ollama, with extra per-model fields
    // (`created`, `owned_by`, …) the parser must ignore.
    let app = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"list","data":[
                    {"id":"mistral-large-latest","object":"model","created":1730000000,"owned_by":"mistral"},
                    {"id":"mistral-small-latest","object":"model","created":1730000001,"owned_by":"mistral"},
                    {"id":"codestral-latest","object":"model","created":1730000002,"owned_by":"mistral"}
                ]}"#,
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let cfg = provider_test_cfg(format!("http://{addr}"), LlmProvider::Mistral);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .get(format!("{chat_url}/v1/models"))
        .send()
        .await
        .expect("get models");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "mistral-large-latest",
            "mistral-small-latest",
            "codestral-latest"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_list_carries_reasoning_capability_hints() {
    // `/v1/models` entries gain a
    // `reasoning: {"levels": […]}` hint for models inside a known
    // family (built-in or operator map); models outside both carry no
    // hint so clients can tell "unknown" from "no levels".
    let app = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"list","data":[
                    {"id":"qwen3:32b","object":"model"},
                    {"id":"llama3.1","object":"model"},
                    {"id":"local-thinker:7b","object":"model"}
                ]}"#,
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut cfg = provider_test_cfg(format!("http://{addr}"), LlmProvider::Ollama);
    cfg.reasoning_models = vec![nagent_server::config::ReasoningModelCapability {
        patterns: vec!["local-thinker*".into()],
        levels: vec!["medium".into()],
    }];
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .get(format!("{chat_url}/v1/models"))
        .send()
        .await
        .expect("get models");
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.expect("json");
    let data = body["data"].as_array().expect("data array");
    let levels_of = |id: &str| -> Option<Vec<String>> {
        data.iter()
            .find(|m| m["id"].as_str() == Some(id))
            .and_then(|m| {
                m["reasoning"]["levels"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
            })
    };
    assert_eq!(
        levels_of("qwen3:32b"),
        Some(vec![
            "low".to_string(),
            "medium".to_string(),
            "high".to_string()
        ])
    );
    assert_eq!(
        levels_of("llama3.1"),
        None,
        "models outside every family carry no hint"
    );
    assert_eq!(
        levels_of("local-thinker:7b"),
        Some(vec!["medium".to_string()])
    );
}

async fn spawn_mistral_tool_round_trip_upstream(
    captured_bodies: Arc<tokio::sync::Mutex<Vec<Value>>>,
    first_call: Arc<Once>,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            let captured_bodies = Arc::clone(&captured_bodies);
            let first_call = Arc::clone(&first_call);
            async move {
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                captured_bodies.lock().await.push(parsed);
                let mut is_first = false;
                first_call.call_once(|| {
                    is_first = true;
                });
                let sse_body = if is_first {
                    concat!(
                        r#"data: {"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_m1","type":"function","function":{"name":"get_datetime","arguments":""}}]},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"timezone\":"}}]},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Europe/Paris\"}"}}]},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m1","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#, "\n\n",
                        "data: [DONE]\n\n",
                    )
                } else {
                    concat!(
                        r#"data: {"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"role":"assistant","content":"It is "},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{"content":"10:00 in Paris."},"finish_reason":null}]}"#, "\n\n",
                        r#"data: {"id":"cmpl-m2","object":"chat.completion.chunk","model":"mistral-small-latest","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}}"#, "\n\n",
                        "data: [DONE]\n\n",
                    )
                };
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("text/event-stream"),
                    )],
                    sse_body.to_string(),
                )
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

async fn start_test_server_with_llm_cfg_and_agents(llm_cfg: LlmConfig) -> String {
    use nagent_agents::AgentConfigs;
    let llm_client = LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new should succeed for test config");
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    let cfgs = AgentConfigs::default();
    let pool = nagent_agents::egress::EgressPool::new();
    let registry = nagent_agents::AgentRegistry::from_config(&cfgs, true, &pool);
    let state = builder
        .with_llm(llm_client)
        .with_agents(registry.clone())
        .build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mistral_recorded_tool_call_round_trips_through_tool_loop() {
    let captured_bodies: Arc<tokio::sync::Mutex<Vec<Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let first_call = Arc::new(Once::new());
    let upstream_url =
        spawn_mistral_tool_round_trip_upstream(captured_bodies.clone(), first_call).await;
    let mut cfg = provider_test_cfg(upstream_url.clone(), LlmProvider::Mistral);
    cfg.max_tokens = Some(2048);
    let url = start_test_server_with_llm_cfg_and_agents(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[{"role":"user","content":"what time is it in Paris?"}],"stream":true,"model":"mistral-small-latest"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");
    assert!(body.contains("data: [DONE]"), "stream must close: {body}");
    assert!(
        body.contains("event: tool_call") && body.contains("\"name\":\"get_datetime\""),
        "tool_call event for get_datetime must be surfaced; got: {body}"
    );
    assert!(
        body.contains("event: tool_result"),
        "tool_result event must be surfaced; got: {body}"
    );
    assert!(
        body.contains("10:00 in Paris."),
        "final assistant content must stream through; got: {body}"
    );

    let bodies = captured_bodies.lock().await.clone();
    assert!(
        bodies.len() >= 2,
        "expected at least 2 upstream rounds, got {}",
        bodies.len()
    );
    for (i, b) in bodies.iter().enumerate() {
        assert!(
            b.get("options").is_none(),
            "round {i} body must not carry `options` on mistral provider: {b}"
        );
        assert_eq!(
            b["max_tokens"],
            Value::from(2048),
            "round {i} body must carry max_tokens"
        );
    }
    let round1_messages = bodies[1]["messages"].as_array().expect("messages");
    let saw_tool_result = round1_messages
        .iter()
        .any(|m| m["role"] == "tool" && m["tool_call_id"] == "call_m1" && m["content"].is_string());
    assert!(saw_tool_result, "round 1 must include the tool result");
}

async fn spawn_flaky_context_upstream(requests: Arc<tokio::sync::Mutex<Vec<Value>>>) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let requests = Arc::clone(&requests);
            move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let requests = Arc::clone(&requests);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let mut seen = requests.lock().await;
                    seen.push(parsed);
                    let call = seen.len();
                    drop(seen);
                    if call == 1 {
                        return (
                            StatusCode::BAD_REQUEST,
                            [("content-type", "application/json")],
                            r#"{"error":{"message":"This model's maximum context length is 128 tokens. However, your messages resulted in 900 tokens.","type":"invalid_request_error","code":"context_length_exceeded"}}"#.to_string(),
                        );
                    }
                    let events = sse_body(&[
                        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"recovered"},"finish_reason":null}]}"#,
                        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":42,"completion_tokens":7}}"#,
                    ]);
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        events,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_400_on_round_zero_surfaces_typed_error() {
    let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let upstream_url = spawn_flaky_context_upstream(Arc::clone(&requests)).await;
    let (url, _) = start_test_server_with_llm(upstream_url, None).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(
            serde_json::json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [{"role": "user", "content": "hi"}],
            })
            .to_string(),
        )
        .send()
        .await
        .unwrap();

    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "round 0 must not auto-rewrite the client history"
    );
    assert_eq!(
        resp.headers()
            .get("x-error-type")
            .and_then(|v| v.to_str().ok()),
        Some("context_length_exceeded")
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"]["type"], "context_length_exceeded");
    let hints = body["error"]["hints"].as_array().expect("hints array");
    assert!(!hints.is_empty(), "the user needs actionable hints");
    let encoded = body.to_string();
    assert!(
        !encoded.contains("\"code\"") && !encoded.contains("invalid_request_error"),
        "only the extracted message may cross, not the upstream envelope: {encoded}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_summarizes_oversized_client_tool_history_before_forwarding() {
    let (_upstream_url, _on_headers, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let (chat_url, _) = start_test_server_with_llm(_upstream_url, None).await;

    let big = "x".repeat(20_000);
    let body = serde_json::json!({
        "messages": [
            { "role": "user", "content": "run tests" },
            { "role": "assistant", "content": null,
              "tool_calls": [
                { "id": "call-1", "type": "function", "function": { "name": "local_exec" } },
                { "id": "call-2", "type": "function", "function": { "name": "local_read_file" } },
              ] },
            { "role": "tool", "tool_call_id": "call-1", "name": "local_exec", "content": big },
            { "role": "tool", "tool_call_id": "call-2", "name": "local_read_file", "content": "small file" },
            { "role": "user", "content": "what failed?" },
        ],
        "stream": true,
        "model": "llama3.1",
    });
    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let captured = on_body.lock().await.take().expect("captured body");
    let messages = captured["messages"].as_array().expect("messages array");
    let tool_msgs: Vec<&Value> = messages.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(tool_msgs.len(), 2);
    let big_out = tool_msgs[0]["content"].as_str().expect("string content");
    assert!(
        big_out.contains("[tool output summarized: local_exec"),
        "oversized tool history must be summarized, got {big_out:.120}"
    );
    assert!(
        !big_out.contains(&"x".repeat(20_000)),
        "raw 20k payload must not reach the upstream"
    );
    assert_eq!(tool_msgs[1]["content"], "small file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reasoning_level_maps_to_openai_compatible_effort_and_is_stripped() {
    // the chat client sends
    // `reasoning: {"level": …}`; the proxy maps it onto the generic
    // OpenAI-compatible `reasoning_effort` knob (Ollama included) and
    // never forwards the client-facing field.
    let (upstream, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let cfg = provider_test_cfg(upstream.clone(), LlmProvider::Ollama);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"model":"qwen3:32b","stream":true,"messages":[{"role":"user","content":"hi"}],"reasoning":{"level":"low"}}"#,
        )
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let _ = on_request
        .lock()
        .await
        .take()
        .expect("upstream must have received a request");
    let body = on_body.lock().await.take().expect("captured body");
    assert_eq!(body["reasoning_effort"], Value::from("low"));
    assert!(
        body.get("think").is_none(),
        "the Ollama-bound `think` knob is gone — the whole OpenAI-compatible family speaks `reasoning_effort`, got: {body}"
    );
    assert!(
        body.get("reasoning").is_none(),
        "the client-facing field must not reach the upstream, got: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_reasoning_level_becomes_a_thinking_block_upstream() {
    // The Anthropic path keeps `reasoning` through
    // `adapt_request_body` and turns it into the `thinking` block in
    // `to_anthropic_body` on every send.
    let (upstream, on_request, on_body) = spawn_capturing_upstream(sse_body(&["ok"])).await;
    let cfg = provider_test_cfg(upstream.clone(), LlmProvider::Anthropic);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"model":"claude-sonnet-4-5","stream":true,"messages":[{"role":"user","content":"hi"}],"reasoning":{"level":"medium"}}"#,
        )
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.bytes().await;

    let _ = on_request
        .lock()
        .await
        .take()
        .expect("upstream must have received a request");
    let body = on_body.lock().await.take().expect("captured body");
    assert_eq!(body["thinking"]["type"], Value::from("enabled"));
    assert_eq!(body["thinking"]["budget_tokens"], Value::from(8192));
    assert!(
        body.get("reasoning").is_none(),
        "the client-facing field must not reach the Anthropic wire, got: {body}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emits_context_usage_event_with_upstream_reported_usage() {
    // Mistral-style round: content chunks, a finish chunk, then the
    // usage chunk with empty choices that `stream_options.include_usage`
    // asks hosted APIs to emit before [DONE].
    let events = vec![
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hello"},"finish_reason":null}]}"#,
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"id":"1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":123,"completion_tokens":7,"total_tokens":130}}"#,
    ];
    let (upstream, _on_request, on_body) = spawn_capturing_upstream(sse_body(&events)).await;
    let cfg = provider_test_cfg(upstream, LlmProvider::Mistral);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"model":"mistral-small-latest","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        )
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.expect("body");

    let sent = on_body.lock().await.take().expect("captured body");
    assert_eq!(
        sent["stream_options"]["include_usage"],
        Value::from(true),
        "the Mistral wire must ask for usage on a streaming request, got: {sent}"
    );

    let frame = body
        .split("\n\n")
        .find(|f| f.starts_with("event: context_usage"))
        .unwrap_or_else(|| panic!("no context_usage frame in: {body}"));
    assert!(
        frame.contains("\"prompt_tokens\":123"),
        "the upstream count must win over the estimate: {frame}"
    );
    assert!(frame.contains("\"estimated\":false"), "{frame}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temperature_lock_follows_the_discovered_model_card() {
    // End-to-end proof of the discovered-first temperature lock
    // (plan 1797532119304 §4.5): the upstream's own model cards
    // declare reasoning support, and the wire rule follows the cards
    // in both directions — a non-family model with `reasoning: true`
    // gets its temperature dropped, a family model (`mistral-5`)
    // whose card declares `reasoning: false` keeps it.
    let on_body = Arc::new(tokio::sync::Mutex::new(None::<Value>));
    let events = vec![
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"Hello"},"finish_reason":null}]}"#,
        r#"{"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    ];
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    [(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    r#"{"object":"list","data":[
                        {"id":"acme-thinker","object":"model","capabilities":{"reasoning":true,"function_calling":true},"max_context_length":131072},
                        {"id":"mistral-5","object":"model","capabilities":{"reasoning":false}}
                    ]}"#,
                )
            }),
        )
        .route(
            "/v1/chat/completions",
            post({
                let on_body = Arc::clone(&on_body);
                let body = sse_body(&events);
                move |req_body: axum::body::Bytes| {
                    let on_body = Arc::clone(&on_body);
                    let body = body.clone();
                    async move {
                        *on_body.lock().await =
                            Some(serde_json::from_slice(&req_body).unwrap_or(Value::Null));
                        (
                            StatusCode::OK,
                            [(
                                header::CONTENT_TYPE,
                                HeaderValue::from_static("text/event-stream"),
                            )],
                            body,
                        )
                    }
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = provider_test_cfg(upstream_url, LlmProvider::Mistral);
    let chat_url = start_test_server_with_llm_cfg(cfg).await;

    // Populate the registry through the server's own models endpoint —
    // the same fetch path /api/features uses on every page load.
    let models = reqwest::get(format!("{chat_url}/v1/models"))
        .await
        .expect("get models");
    assert_eq!(models.status(), StatusCode::OK);

    async fn post_chat(
        chat_url: &str,
        on_body: &Arc<tokio::sync::Mutex<Option<Value>>>,
        model: &str,
    ) -> Value {
        let resp = reqwest::Client::new()
            .post(format!("{chat_url}/v1/chat/completions"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(format!(
                r#"{{"model":"{model}","stream":true,"temperature":0.7,"messages":[{{"role":"user","content":"hi"}}]}}"#
            ))
            .send()
            .await
            .expect("post chat");
        assert_eq!(resp.status(), StatusCode::OK);
        on_body.lock().await.take().expect("captured body")
    }

    let sent = post_chat(&chat_url, &on_body, "acme-thinker").await;
    assert!(
        sent.get("temperature").is_none(),
        "a discovered reasoning card locks the temperature even outside the builtin families, got: {sent}"
    );

    let sent = post_chat(&chat_url, &on_body, "mistral-5").await;
    assert_eq!(
        sent["temperature"],
        Value::from(0.7),
        "a card declaring reasoning:false un-locks a family model, got: {sent}"
    );

    // The discovered tier drives the reasoning knob on the wire too:
    // the level the UI hint offers must actually reach the upstream.
    let resp = reqwest::Client::new()
        .post(format!("{chat_url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"model":"acme-thinker","stream":true,"reasoning":{"level":"high"},"messages":[{"role":"user","content":"hi"}]}"#,
        )
        .send()
        .await
        .expect("post chat");
    assert_eq!(resp.status(), StatusCode::OK);
    let sent = on_body.lock().await.take().expect("captured body");
    assert_eq!(
        sent["reasoning_effort"],
        Value::from("high"),
        "a discovered reasoning card maps the level onto the wire, got: {sent}"
    );
    assert!(sent.get("reasoning").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn temperature_locked_400_on_round_zero_surfaces_typed_error() {
    // Safety-net scenario (plan 1797532119304 §4.4): the wire rules
    // did NOT lock this model (no family, no discovered card), the
    // client sent a temperature, and the upstream still answered
    // Mistral 3051. Round 0 must turn the raw 400 into the structured
    // temperature_controlled_by_reasoning error with hints.
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"error","message":"temperature is controlled by reasoning_effort for this model; omit it or use 1.0","type":"invalid_request_error","code":"3051"}"#,
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = provider_test_cfg(upstream_url, LlmProvider::Mistral);
    let url = start_test_server_with_llm_cfg(cfg).await;

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            r#"{"model":"acme-unlocked","stream":true,"temperature":0.7,"messages":[{"role":"user","content":"hi"}]}"#,
        )
        .send()
        .await
        .expect("post chat");

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        resp.headers()
            .get("x-error-type")
            .and_then(|v| v.to_str().ok()),
        Some("temperature_controlled_by_reasoning")
    );
    let body: Value = resp.json().await.expect("json body");
    assert_eq!(body["error"]["type"], "temperature_controlled_by_reasoning");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("reasoning_effort")),
        "the upstream message crosses: {body}"
    );
    let hints = body["error"]["hints"].as_array().expect("hints array");
    assert!(!hints.is_empty(), "the user needs actionable hints");
    let encoded = body.to_string();
    assert!(
        !encoded.contains("\"code\"") && !encoded.contains("invalid_request_error"),
        "only the extracted message may cross, not the upstream envelope: {encoded}"
    );
}
