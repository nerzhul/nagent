//! `GET /api/features` — feature-discovery endpoint for the
//! frontend.
//!
//! Verifies the JSON shape, the gating logic (each flag tracks
//! the corresponding `AppState` field), and the auth posture
//! (the route lives under the protected subtree so
//! `RequireAuth` returns 401 for anonymous callers when
//! `auth.enabled = true`).
//!
//! Mirrors the harness used by `tests/auth_gating.rs` — in-memory
//! sqlite for the auth DB, real `AuthStore::migrate()`, real
//! `build_router` so we exercise the full axum stack via
//! `tower::ServiceExt::oneshot`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};

use nagent_server::AppState;
use nagent_server::config::{AuthBackendKind, AuthConfig, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

async fn connect_db(cfg: &AuthConfig) -> nagent_db::Db {
    let opts: nagent_db::DbOptions = cfg.into();
    nagent_db::Db::connect(&opts).await.expect("store connects")
}

async fn build_state_with_features(
    documents_enabled: bool,
    llm_enabled: bool,
) -> (Arc<AppState>, nagent_db::Db) {
    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_test_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.expect("migrations must apply");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg.clone();
    Arc::make_mut(&mut builder.config).documents.enabled = documents_enabled;
    builder = builder.with_auth(auth_store.clone());

    let documents = if documents_enabled {
        Some(nagent_server::documents::DocumentStore::new(
            auth_store.clone(),
            100_000,
            20,
            20_000,
            std::path::PathBuf::from("/tmp/features-test-cache"),
            0,
            30,
        ))
    } else {
        None
    };
    if let Some(store) = documents {
        builder = builder.with_documents(store);
    }
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    if llm_enabled {
        let llm_cfg = LlmConfig {
            enabled: true,
            base_url: "http://127.0.0.1:1".into(),
            ..LlmConfig::default()
        };
        Arc::make_mut(&mut builder.config).llm = llm_cfg.clone();
        builder = builder
            .with_llm(nagent_server::llm::LlmClient::new(Arc::new(llm_cfg)).expect("LLM stub"));
    }
    let state = builder.build();
    (state, auth_store)
}

async fn login_cookie(store: &nagent_db::Db, email: &str) -> String {
    let user_id = store
        .admin()
        .users
        .create(email, "Alice", "local", Some(b"hash"))
        .await
        .expect("create_user");
    let session = store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(60), None, None)
        .await
        .expect("create_session");
    format!(
        "nagent_session={}",
        session
            .plaintext_token
            .as_deref()
            .unwrap_or("missing-token")
    )
}

#[tokio::test]
async fn features_returns_all_disabled_when_subsystems_off() {
    let (state, store) = build_state_with_features(false, false).await;
    let app = build_router(state);
    let cookie = login_cookie(&store, "alice@test.invalid").await;

    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "GET /api/features must return 200 for an authenticated caller"
    );
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.starts_with("application/json"),
        "/api/features must be JSON, got content-type {ct}"
    );
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes).expect("body must parse as JSON");
    assert_eq!(
        body["documents"], false,
        "documents flag must be false (no documents subsystem wired)"
    );
    assert_eq!(
        body["llm"], false,
        "llm flag must be false (LLM proxy not wired)"
    );
    assert_eq!(
        body["llm_models"],
        serde_json::json!([]),
        "llm_models must be an empty array when LLM is disabled (the dropdown should never list phantom models)"
    );
    assert_eq!(
        body["llm_provider"],
        serde_json::Value::Null,
        "llm_provider must be null when the LLM proxy is not wired"
    );
    assert_eq!(
        body["tts"], true,
        "tts flag must be true (the test config sets [voice.external], so the external voice service is configured)"
    );
    assert_eq!(
        body["stt"], true,
        "stt flag must be true (the test config sets [voice.external])"
    );
    assert_eq!(
        body["voice_embedded"], false,
        "voice_embedded is always false: this binary never embeds the voice pipeline"
    );
    assert_eq!(
        body["agents"], false,
        "agents flag must be false (no agent registry)"
    );
    assert_eq!(
        body["chat_sessions"], true,
        "chat_sessions flag must be true (auth DB is reachable so the ChatSessions handle was built)"
    );
    assert_eq!(
        body["agent_names"],
        serde_json::json!([]),
        "agent_names must be an empty array"
    );
    assert_eq!(
        body["tools"],
        serde_json::json!([]),
        "tools must be an empty array"
    );
}

#[tokio::test]
async fn features_reflects_runtime_configuration() {
    let (state, store) = build_state_with_features(true, true).await;
    let app = build_router(state);
    let cookie = login_cookie(&store, "bob@test.invalid").await;

    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(body["documents"], true);
    assert_eq!(body["llm"], true);
    assert_eq!(
        body["llm_models"],
        serde_json::json!(["llama3.1"]),
        "llm_models must collapse to [default_model] when the upstream fetch fails (offline fallback)"
    );
    assert_eq!(body["tts"], true);
    assert_eq!(
        body["stt"], true,
        "stt flag must reflect [voice.external] being configured"
    );
    assert_eq!(body["agents"], false);
    assert_eq!(body["chat_sessions"], true);
}

/// Without `[voice.external]` the `/api/features` flags report
/// `stt: false` / `tts: false` (no external voice service configured,
/// and there is no in-process pipeline either),
/// so the frontend hides every voice control. The endpoint must
/// still answer 200 and the other flags must stay unaffected.
#[tokio::test]
async fn features_voice_external_unset_reports_false() {
    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_no_stt_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.expect("migrations must apply");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).voice.external = None;
    Arc::make_mut(&mut builder.config).auth = auth_cfg.clone();
    builder = builder.with_auth(auth_store.clone());
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    let state = builder.build();

    let app = build_router(state);
    let cookie = login_cookie(&auth_store, "eve@test.invalid").await;

    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(
        body["stt"], false,
        "stt flag must be false when [voice.external] is unset"
    );
    assert_eq!(body["tts"], false);
    assert_eq!(body["voice_embedded"], false);
}

#[tokio::test]
async fn healthz_returns_200() {
    let state = app_state().build();
    let app = build_router(state);
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn metrics_returns_prometheus_text() {
    // `/metrics` is public (like `/healthz`) and serves the
    // process-wide counters in Prometheus text exposition format. The
    // registry is a process-global static shared across the test
    // process, so assert the shape, never an exact count.
    let state = app_state().build();
    let app = build_router(state);
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(ct.starts_with("text/plain"), "content-type was {ct}");
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("# TYPE nagent_runs_started_total counter"));
    // The value line starts at the beginning of a line (the `# TYPE`
    // comment does not), so match the name+space+value shape.
    assert!(text.contains("\nnagent_runs_started_total "));
    assert!(text.contains("\nnagent_runs_succeeded_total "));
    assert!(text.contains("\nnagent_approvals_approved_total "));
    assert!(text.contains("\nnagent_approvals_denied_total "));
}

#[tokio::test]
async fn features_anonymous_returns_401_when_auth_enabled() {
    let (state, _store) = build_state_with_features(false, false).await;
    let app = build_router(state);
    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "anonymous /api/features must 401 when auth is enabled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn features_llm_models_reflects_upstream_list() {
    use axum::Router;
    use axum::routing::get;

    let app_upstream = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"list","data":[{"id":"qwen2.5:14b","object":"model"},{"id":"llama3.1","object":"model"},{"id":"deepseek-r1:14b","object":"model"}]}"#,
            )
        }),
    );
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", upstream_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, app_upstream).await;
    });

    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_upstream_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.expect("migrations must apply");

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
        provider: LlmProvider::Mistral,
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
    let llm_client = nagent_server::llm::LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new must succeed");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg;
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    builder = builder.with_auth(auth_store.clone());
    builder = builder.with_llm(llm_client);
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    let state = builder.build();

    let app = build_router(state);
    let cookie = login_cookie(&auth_store, "carol@test.invalid").await;

    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    let models: Vec<&str> = body["llm_models"]
        .as_array()
        .expect("llm_models must be an array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(
        models,
        vec!["qwen2.5:14b", "llama3.1", "deepseek-r1:14b"],
        "llm_models must mirror the upstream /v1/models list byte-for-byte so an operator who pulled a model sees it in the dropdown"
    );
    assert_eq!(
        body["llm_provider"].as_str(),
        Some("mistral"),
        "llm_provider must surface the resolved [llm].provider so the chat UI can pick the right model_not_found hint"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn features_llm_reasoning_hints_and_defaults() {
    use axum::Router;
    use axum::routing::get;

    // One reasoning-capable builtin (qwen3), one outside every family
    // (llama3.1), one matched by an operator map entry.
    let app_upstream = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"list","data":[{"id":"qwen3:32b","object":"model"},{"id":"llama3.1","object":"model"},{"id":"local-thinker:7b","object":"model"}]}"#,
            )
        }),
    );
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", upstream_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, app_upstream).await;
    });

    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_reasoning_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.expect("migrations must apply");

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

        reasoning_models: vec![nagent_server::config::ReasoningModelCapability {
            patterns: vec!["local-thinker*".into()],
            levels: vec!["medium".into()],
        }],
        reasoning_default: nagent_server::config::ReasoningDefaultLevel::Low,
    };
    let llm_client = nagent_server::llm::LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new must succeed");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg;
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    builder = builder.with_auth(auth_store.clone());
    builder = builder.with_llm(llm_client);
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    let state = builder.build();

    let app = build_router(state);
    let cookie = login_cookie(&auth_store, "carol@test.invalid").await;

    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();

    // the Settings → LLM surface reads the
    // server default + the capability-map source from here.
    assert_eq!(
        body["llm_reasoning"]["default"].as_str(),
        Some("low"),
        "llm_reasoning.default must mirror [llm].reasoning_default"
    );
    assert_eq!(
        body["llm_reasoning"]["operator_entries"].as_u64(),
        Some(1),
        "llm_reasoning.operator_entries must count the [llm].reasoning_models entries"
    );

    let group = body["llm_model_groups"][0]["models"]
        .as_array()
        .expect("internal group models");
    let levels_of = |id: &str| -> Option<Vec<String>> {
        group
            .iter()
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
        ]),
        "builtin reasoning families must carry the full level hint"
    );
    assert_eq!(
        levels_of("llama3.1"),
        None,
        "models outside every family must carry no hint (selector shows every level)"
    );
    assert_eq!(
        levels_of("local-thinker:7b"),
        Some(vec!["medium".to_string()]),
        "the operator map must extend the hints additively"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn features_llm_models_falls_back_when_upstream_unreachable() {
    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_fallback_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.unwrap();

    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: "http://127.0.0.1:1".into(),
        default_model: "fallback-model".into(),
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
    let llm_client = nagent_server::llm::LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new must succeed");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg;
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    builder = builder.with_auth(auth_store.clone());
    builder = builder.with_llm(llm_client);
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    let state = builder.build();

    let app = build_router(state);
    let cookie = login_cookie(&auth_store, "dave@test.invalid").await;

    let started = std::time::Instant::now();
    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "/api/features must respond within the UPSTREAM_MODELS_TIMEOUT bound even when the upstream is unreachable, took {:?}",
        started.elapsed()
    );
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(
        body["llm_models"],
        serde_json::json!(["fallback-model"]),
        "upstream unreachable must collapse to [default_model] — empty array would break the dropdown contract"
    );
    assert_eq!(
        body["llm_provider"].as_str(),
        Some("ollama"),
        "default provider must surface as ollama when [llm].provider is unset"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn features_model_capabilities_are_discovered_from_cards() {
    use axum::Router;
    use axum::routing::get;

    // Rich Mistral-style cards: one reasoning model outside every
    // builtin family, one family model whose card declares
    // reasoning:false, one bare id. Proves the discovered tier
    // overrides the family lists in both directions and that the
    // capabilities object reaches the UI (plan 1797532119304 §6/§7).
    let app_upstream = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("application/json"),
                )],
                r#"{"object":"list","data":[
                    {"id":"mistral-medium-3","object":"model","capabilities":{"reasoning":true,"function_calling":true},"max_context_length":131072},
                    {"id":"mistral-5","object":"model","capabilities":{"reasoning":false}},
                    {"id":"mistral-small-latest","object":"model"}
                ]}"#,
            )
        }),
    );
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}", upstream_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, app_upstream).await;
    });

    let auth_cfg = AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:features_caps_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        },
        ..AuthConfig::default()
    };
    let auth_store = connect_db(&auth_cfg).await;
    auth_store.migrate().await.expect("migrations must apply");

    let llm_cfg = LlmConfig {
        enabled: true,
        base_url: upstream_url.clone(),
        default_model: "mistral-small-latest".into(),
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
        provider: LlmProvider::Mistral,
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
    let llm_client = nagent_server::llm::LlmClient::new(Arc::new(llm_cfg.clone()))
        .expect("LlmClient::new must succeed");

    let mut builder = app_state();
    Arc::make_mut(&mut builder.config).auth = auth_cfg;
    Arc::make_mut(&mut builder.config).llm = llm_cfg;
    builder = builder.with_auth(auth_store.clone());
    builder = builder.with_llm(llm_client);
    builder = builder.with_chat_sessions(nagent_server::chat::sessions::ChatSessions::new(
        auth_store.admin().chat_sessions.clone(),
    ));
    let state = builder.build();

    let app = build_router(state);
    let cookie = login_cookie(&auth_store, "carol@test.invalid").await;

    let resp = app
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();

    let group = body["llm_model_groups"][0]["models"]
        .as_array()
        .expect("internal group models");
    let entry = |id: &str| -> &serde_json::Value {
        group
            .iter()
            .find(|m| m["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("model {id} must be listed"))
    };

    // Discovered reasoning:true on a non-family model → full hint +
    // capabilities object, though no builtin family covers it.
    let medium = entry("mistral-medium-3");
    assert_eq!(
        medium["reasoning"]["levels"],
        serde_json::json!(["low", "medium", "high"]),
        "a discovered reasoning card hints the standard levels"
    );
    assert_eq!(
        medium["capabilities"]["source"].as_str(),
        Some("discovered")
    );
    assert_eq!(medium["capabilities"]["reasoning"].as_bool(), Some(true));
    assert_eq!(
        medium["capabilities"]["max_context_length"].as_u64(),
        Some(131_072)
    );
    assert_eq!(
        medium["capabilities"]["function_calling"].as_bool(),
        Some(true)
    );

    // Discovered reasoning:false on a family model → the card wins
    // over the builtin mistral-5 family: no hint.
    let five = entry("mistral-5");
    assert!(
        five.get("reasoning").is_none(),
        "a card declaring reasoning:false overrides the family hint"
    );
    assert_eq!(five["capabilities"]["reasoning"].as_bool(), Some(false));

    // Bare id → no discovered fields → no capabilities object.
    let small = entry("mistral-small-latest");
    assert!(small.get("reasoning").is_none());
    assert!(
        small.get("capabilities").is_none(),
        "a bare-id card carries no discovered capabilities"
    );

    // The fetch also recorded the cards into the registry, so the
    // wire rules resolve discovered-first from here on.
    let key = nagent_server::llm::capabilities::upstream_key(&upstream_url);
    let card = nagent_server::llm::capabilities::lookup_discovered(&key, "mistral-medium-3")
        .expect("the features fetch must record the listing");
    assert_eq!(card.reasoning, Some(true));
    assert_eq!(card.max_context_length, Some(131_072));
}
