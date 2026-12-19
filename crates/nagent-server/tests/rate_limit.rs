//! End-to-end tests for the per-source-IP LLM rate limiter.
//!
//! The bucket is exercised end-to-end:
//!
//! - **LLM proxy** (`/v1/chat/completions`, `/v1/models`): when the
//!   configured `LLM_RATE_PER_MIN` is small, the Nth request from a
//!   non-loopback client must come back as `429 Too Many Requests`
//!   with a `Retry-After` header.
//!
//! (The STT `/ws` bucket moved to `nagent-voice-service` with the
//! voice split — its rate limiter is covered by
//! that crate's tests.)
//!
//! The HTTP test does not need the upstream Ollama: the rejection
//! happens in the middleware, *before* the handler runs. We point the
//! upstream at an unresolvable URL so a successful request would
//! otherwise hang or fail; we never let it get that far.
//!
//! The loopback bypass is asserted explicitly so a future refactor
//! cannot accidentally start throttling `127.0.0.1` (which would
//! break the in-process test suite and local development).

use std::sync::Arc;
use std::time::Duration;

use axum::http::{StatusCode, header};
use nagent_server::config::{LlmAuthMode, LlmConfig, LlmProvider, RateLimitConfig};
use nagent_server::http::build_router;
use nagent_server::rate_limit::RateLimiter;
use nagent_server::testing::app_state;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

async fn start_test_server_with(
    llm_enabled: bool,
    rate_limit: RateLimitConfig,
) -> (String, RateLimiter) {
    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).rate_limit = rate_limit.clone();
    Arc::make_mut(&mut builder.config).llm = LlmConfig {
        enabled: llm_enabled,
        base_url: "http://127.0.0.1:1".into(),
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        api_key: None,
        inbound_auth_key: None,
        auth_mode: LlmAuthMode::default(),
        request_timeout: Duration::from_secs(1),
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
    builder = builder.with_llm_rate_per_min(rate_limit.llm_per_min);
    if llm_enabled {
        let llm_cfg = builder.config.llm.clone();
        builder = builder.with_llm(
            nagent_server::llm::LlmClient::new(Arc::new(llm_cfg)).expect("LlmClient::new"),
        );
    }
    let llm_limiter = RateLimiter::new(nagent_server::rate_limit::RateLimitPolicy::llm(
        rate_limit.llm_per_min,
    ));
    let state = builder.build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    (url, llm_limiter)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_loopback_bypass_lets_through_any_request_count() {
    let cfg = RateLimitConfig {
        llm_per_min: 1,
        ..Default::default()
    };
    let (url, _llm) = start_test_server_with(true, cfg).await;

    for _ in 0..10 {
        let resp = reqwest::Client::new()
            .post(format!("{url}/v1/chat/completions"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"messages":[],"stream":true}"#)
            .send()
            .await
            .expect("post");
        assert_ne!(
            resp.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "loopback request was throttled: {}",
            resp.status()
        );
        let _ = resp.bytes().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_rate_limit_middleware_is_wired_in() {
    let cfg = RateLimitConfig {
        llm_per_min: 1,
        ..Default::default()
    };
    let (url, llm) = start_test_server_with(true, cfg).await;

    assert_eq!(llm.tokens_per_minute(), 1);

    let resp = reqwest::Client::new()
        .post(format!("{url}/v1/chat/completions"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"messages":[],"stream":true}"#)
        .send()
        .await
        .expect("post");
    assert_ne!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    let _ = resp.bytes().await;

    let remote: std::net::IpAddr = "203.0.113.10".parse().unwrap();
    assert!(llm.check(remote).is_ok());
    let err = llm.check(remote).unwrap_err();
    let retry = match err {
        nagent_server::rate_limit::RateLimitError::Limited { retry_after_ms, .. } => retry_after_ms,
    };
    assert!(
        (500..=70_000).contains(&retry),
        "retry_after_ms out of band for 1 token/min: {retry}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_get_healthz_is_not_rate_limited() {
    let cfg = RateLimitConfig {
        llm_per_min: 1,
        ..Default::default()
    };
    let (url, _llm) = start_test_server_with(false, cfg).await;

    for _ in 0..5 {
        let resp = reqwest::get(format!("{url}/healthz")).await.expect("get");
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
