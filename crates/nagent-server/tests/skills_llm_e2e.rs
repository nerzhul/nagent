//! Phase 2/3 wiring end-to-end tests for the per-user skills
//! subsystem (plan 1796053196518):
//!
//! 1. The LLM proxy injects the per-user skills block at
//!    `messages[1]` when the caller is authenticated and
//!    `LlmState.skill_source` is wired, with the BM25-relevant
//!    skill ranked first against the latest user message.
//! 2. The block is absent when no source is wired, and the
//!    `LLM_ALLOW_USER_SKILLS=false` kill-switch strips it even
//!    when a source is wired (defensive second layer).
//! 3. `GET /v1/agents` lists `load_skill` / `save_skill` (with the
//!    `skills-agent` feature) and `POST /v1/agents/save_skill/invoke`
//!    404s — AGENTS.md §9 removed the direct-invoke route, so no
//!    HTTP path can reach `save_skill` without the approval card.
//! 4. `GET /api/features` reports `skills: true` only when the
//!    source is wired.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode, header};
use axum::routing::post;
use nagent_db::NewSkill;
use tower::ServiceExt;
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
    app: Router,
    store: nagent_db::Db,
    user: Uuid,
    bearer: String,
    cookie: String,
    csrf: String,
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
}

/// Upstream that records every request body and answers with a
/// minimal non-streaming-looking SSE turn (the proxy accepts it).
async fn spawn_capturing_upstream(
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let captured = Arc::clone(&captured);
            move |_headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let captured = Arc::clone(&captured);
                async move {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                        captured.lock().await.push(v);
                    }
                    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n";
                    (
                        StatusCode::OK,
                        [(
                            header::CONTENT_TYPE,
                            axum::http::HeaderValue::from_static("text/event-stream"),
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

/// Boot the full router with auth + LLM (pointing at the capturing
/// upstream) + the DB-backed skill source. `allow_user_skills`
/// toggles the kill-switch flag on the LLM config.
async fn boot(tag: &str, allow_user_skills: bool, with_source: bool) -> Harness {
    let store = temp_store(tag).await;
    let user = store
        .admin()
        .users
        .create(&format!("{tag}@example.com"), "U", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create session");
    let token = session.plaintext_token.clone().expect("token");
    let bearer = format!("Bearer {token}");
    let cookie = format!("nagent_session={token}");
    let csrf = session.csrf_token.clone();

    let captured = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let upstream = spawn_capturing_upstream(Arc::clone(&captured)).await;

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
    cfg.llm.allow_user_skills = allow_user_skills;
    let llm_client =
        nagent_server::llm::LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    // `build_registry` installs process-wide IMAP/SMTP impl slots
    // that panic on a second call, so share one registry across the
    // tests in this binary (same pattern as tests/agents.rs).
    static REGISTRY: std::sync::OnceLock<nagent_server::agents::AgentRegistry> =
        std::sync::OnceLock::new();
    let registry = REGISTRY
        .get_or_init(|| {
            nagent_server::agents::build_registry(&cfg.agents.clone(), None, None, None, None)
        })
        .clone();
    builder = builder
        .with_auth(store.clone())
        .with_llm(llm_client)
        .with_agents(registry);
    if with_source {
        builder = builder.with_skill_source(Arc::new(
            nagent_server::skills::adapter::UserDbSkillSource::new(store.clone()),
        ));
    }
    let state = builder.build();
    let app = nagent_server::http::build_router(state);
    Harness {
        app,
        store,
        user,
        bearer,
        cookie,
        csrf,
        captured,
    }
}

async fn seed_skills(h: &Harness) {
    let skills = h.store.for_user(h.user).skills();
    skills
        .create(NewSkill {
            name: "pr-review".into(),
            description: "review a pull request like a senior Rust dev".into(),
            body: "# PR review\n...".into(),
            enabled: true,
            position: 0,
        })
        .await
        .expect("seed pr-review");
    skills
        .create(NewSkill {
            name: "deploy".into(),
            description: "deploy the app to production".into(),
            body: "# Deploy\n...".into(),
            enabled: true,
            position: 1,
        })
        .await
        .expect("seed deploy");
    skills
        .create(NewSkill {
            name: "off-skill".into(),
            description: "disabled skill must not be listed".into(),
            body: "# off\n...".into(),
            enabled: false,
            position: 2,
        })
        .await
        .expect("seed off-skill");
}

async fn post_chat(h: &Harness, user_message: &str) -> serde_json::Value {
    let body = serde_json::json!({
        "model": "llama3.1",
        "messages": [ { "role": "user", "content": user_message } ],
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
                .header("authorization", &h.bearer)
                .header("x-csrf-token", &h.csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let guard = h.captured.lock().await;
    guard.last().cloned().expect("upstream captured a body")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_injects_skills_block_bm25_ranked_in_head_system_region() {
    let h = boot("skills_inj", true, true).await;
    seed_skills(&h).await;

    let forwarded = post_chat(&h, "please review my pull request").await;
    let messages = forwarded["messages"].as_array().expect("messages");
    assert!(
        messages.len() >= 2,
        "the skills block must add a system message, got {messages:?}"
    );
    // Ephemeral system blocks stack in the contiguous HEAD system
    // region: the L7 rebuild (`rebuild_conversation_in_body`) keeps
    // `take_while(role = system)` from the front of the array and
    // replays the persisted conversation after it, so a block outside
    // the head region would be dropped on session-bound turns.
    let head_len = messages
        .iter()
        .take_while(|m| m["role"] == "system")
        .count();
    assert_eq!(
        head_len, 1,
        "the head system region holds only the skills block: {messages:?}"
    );
    let block = messages[0]["content"].as_str().expect("string content");
    assert_eq!(messages[0]["role"], "system");
    assert!(
        block.starts_with(nagent_server::llm::prompt::USER_SKILLS_MARKER),
        "messages[0] must be the skills block, got: {block}"
    );
    assert!(
        block.contains("pr-review"),
        "block lists pr-review: {block}"
    );
    assert!(block.contains("deploy"), "block lists deploy: {block}");
    assert!(
        !block.contains("off-skill"),
        "disabled skills are never listed: {block}"
    );
    let pr = block.find("pr-review").unwrap();
    let dep = block.find("deploy").unwrap();
    assert!(
        pr < dep,
        "BM25 must rank pr-review first for a PR query: {block}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_skips_skills_block_without_source() {
    let h = boot("skills_nosrc", true, false).await;
    seed_skills(&h).await;

    let forwarded = post_chat(&h, "review my PR").await;
    let messages = forwarded["messages"].as_array().expect("messages");
    let has_block = messages.iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|c| c.starts_with(nagent_server::llm::prompt::USER_SKILLS_MARKER))
    });
    assert!(!has_block, "no skill source wired → no skills block");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_kill_switch_strips_skills_block() {
    // Source wired, but LLM_ALLOW_USER_SKILLS=false: the defensive
    // strip in privacy.rs must remove the block even if it was
    // injected.
    let h = boot("skills_kill", false, true).await;
    seed_skills(&h).await;

    let forwarded = post_chat(&h, "review my PR").await;
    let messages = forwarded["messages"].as_array().expect("messages");
    let has_block = messages.iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|c| c.starts_with(nagent_server::llm::prompt::USER_SKILLS_MARKER))
    });
    assert!(
        !has_block,
        "LLM_ALLOW_USER_SKILLS=false must strip the skills block"
    );
}

#[cfg(feature = "skills-agent")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_list_includes_skill_agents_and_invoke_route_404s() {
    let h = boot("skills_agents", true, true).await;

    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/v1/agents")
                .header("authorization", &h.bearer)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    let names: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"load_skill"), "load_skill in {names:?}");
    assert!(names.contains(&"save_skill"), "save_skill in {names:?}");

    // AGENTS.md §9: the direct-invoke route is deleted in every
    // build, so no HTTP path can reach `save_skill` without the
    // approval card.
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/v1/agents/save_skill/invoke")
                .header("host", "example.com")
                .header("authorization", &h.bearer)
                .header("x-csrf-token", &h.csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "POST /v1/agents/save_skill/invoke must 404 (route deleted)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn features_flag_reflects_skill_source_wiring() {
    let h = boot("skills_feat_on", true, true).await;
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", &h.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["skills"], true, "skills flag must be true when wired");

    let h2 = boot("skills_feat_off", true, false).await;
    let resp = h2
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .uri("/api/features")
                .header("cookie", &h2.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        body["skills"], false,
        "skills flag must be false when not wired"
    );
}
