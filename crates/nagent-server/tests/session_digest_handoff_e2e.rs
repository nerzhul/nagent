//! `session_digest_handoff_e2e` — the PM2 cross-session handoff
//! injection contract (plan 1797586592010 §3.3, §9.1).
//!
//! Two sessions on ONE project, a mock upstream that records the
//! request bodies, and the assertions the plan names:
//!
//! - a NEW EMPTY session receives the latest OTHER-session digest in
//!   a fenced `<project_session_digest>` block;
//! - the source session (and any non-empty session) never
//!   re-receives it;
//! - the digest block stays inside the shared ~4 KiB budget and behind
//!   the untrusted-input fence;
//! - the user `memory_enabled` opt-in gates the injection;
//! - no worktree / message copying happens (the handoff is injection
//!   only — asserted by the captured request shape).
//!
//! Mirrors the `chat_compaction_e2e.rs` harness (real TCP upstream +
//! `build_router`).

use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderValue, StatusCode, header};
use axum::routing::post;
use nagent_server::config::{AuthBackendKind, AuthConfig, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::credentials::key::CredentialsKey;
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use nagent_server::project_memories::adapter::UserDbProjectMemorySource;
use nagent_server::testing::app_state;
use uuid::Uuid;

const DIGEST_BODY: &str = "DIGEST-BODY-OF-SOURCE-SESSION";

fn test_key() -> Arc<CredentialsKey> {
    Arc::new(CredentialsKey::from_hex(&"12".repeat(32)).expect("64-hex test key"))
}

/// Mock upstream: records every request body; every streaming call
/// answers a final content turn.
async fn spawn_upstream(captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let captured = Arc::clone(&captured);
            move |_headers: axum::http::HeaderMap, body: Bytes| {
                let captured = Arc::clone(&captured);
                async move {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or_default();
                    captured.lock().await.push(parsed.clone());
                    let sse = "data: {\"id\":\"f\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":2,\"total_tokens\":102}}\n\n\
                         data: {\"id\":\"f\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                         data: [DONE]\n\n";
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
    key: Arc<CredentialsKey>,
    project_key: String,
    captured: Arc<tokio::sync::Mutex<Vec<serde_json::Value>>>,
}

async fn boot(tag: &str) -> Harness {
    let store_cfg = AuthConfig {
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
            "Handoff",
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
    let upstream = spawn_upstream(Arc::clone(&captured)).await;

    // The sandbox base dir + one sandbox root (not a git repo → the
    // project key falls back to `path:<canonical root>`).
    let base_dir = std::env::temp_dir().join(format!("nagent-handoff-{tag}-{}", Uuid::new_v4()));
    let sandbox_root = base_dir.join("sb");
    std::fs::create_dir_all(&sandbox_root).expect("sandbox root");
    let canonical = sandbox_root.canonicalize().expect("canonical root");
    let project_key = format!("path:{}", canonical.display());

    let key = test_key();
    let mut builder = app_state();
    let cfg = Arc::make_mut(&mut builder.config);
    cfg.auth = store_cfg;
    cfg.allowed_origins.origins = vec!["https://example.com".into()];
    cfg.sandboxes.enabled = true;
    cfg.sandboxes.base_dir = Some(base_dir);
    cfg.llm = LlmConfig {
        enabled: true,
        base_url: upstream,
        default_model: "llama3.1".into(),
        visible_models: "\"all\"".into(),
        provider: LlmProvider::Ollama,
        ..Default::default()
    };
    builder.credentials_key = Some(key.clone());

    let llm_client = LlmClient::new(Arc::new(cfg.llm.clone())).expect("LlmClient::new");
    static REGISTRY: OnceLock<nagent_server::agents::AgentRegistry> = OnceLock::new();
    let registry = REGISTRY
        .get_or_init(|| {
            nagent_server::agents::build_registry(&cfg.agents.clone(), None, None, None, None)
        })
        .clone();
    let router = Arc::new(nagent_agents::ToolsRouter::from_registry(&registry));

    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    // The PM2 injection source + writer (the production post-boot
    // patch wires the same pair in app.rs).
    let source = Arc::new(UserDbProjectMemorySource::new(store.clone(), key.clone()));
    let writer = Arc::new(UserDbProjectMemorySource::new(store.clone(), key.clone()));
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .with_llm(llm_client)
        .with_agents(registry)
        .with_tools_router(router)
        .with_project_injection(source, writer)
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
        key,
        project_key,
        captured,
    }
}

/// Create the ONE sandbox shared by every session of a test. The root
/// is the canonical sandbox dir recorded at boot (recovered from the
/// `path:` project key).
async fn make_sandbox(h: &Harness) -> Uuid {
    let root = h
        .project_key
        .strip_prefix("path:")
        .expect("path project key")
        .to_string();
    let sandbox = h
        .store
        .for_user(h.user)
        .sandboxes()
        .create(nagent_db::sandboxes::NewSandbox {
            name: format!("sb-{}", Uuid::new_v4()),
            root,
        })
        .await
        .expect("create sandbox");
    sandbox.id
}

/// Bind a fresh EMPTY chat session to `sandbox_id`.
async fn bind_empty_session(h: &Harness, sandbox_id: Uuid) -> Uuid {
    let sid = Uuid::new_v4();
    let scoped = h.store.for_user(h.user).chat_sessions();
    scoped.bind(sid).await.expect("bind session");
    scoped
        .set_sandbox(&sid.to_string(), Some(sandbox_id))
        .await
        .expect("attach sandbox");
    sid
}

/// Seed one user message into a session (makes it non-empty).
async fn seed_message(h: &Harness, sid: Uuid) {
    h.store
        .for_user(h.user)
        .chat_messages()
        .append(
            sid,
            nagent_db::chat_messages::NewMessage {
                id: Uuid::new_v4(),
                role: "user".into(),
                content: "seed message".into(),
                model: None,
                reasoning: None,
                tool_calls: None,
            },
        )
        .await
        .expect("append message");
}

/// Seed the automatic digest of `source_sid` under the project.
async fn seed_digest(h: &Harness, source_sid: Uuid) {
    let sealed =
        nagent_server::credentials::crypto::encrypt(&h.key, DIGEST_BODY).expect("encrypt digest");
    h.store
        .for_user(h.user)
        .project_memories()
        .upsert_automatic_digest(nagent_db::types::NewAutomaticDigest {
            project_key: h.project_key.clone(),
            content_nonce: sealed.nonce,
            content_ciphertext: sealed.ciphertext,
            confidence: 1.0,
            source_session_id: source_sid,
        })
        .await
        .expect("upsert digest");
}

/// Enable the user memory opt-in (the baseline migration defaults it off).
async fn enable_memory(h: &Harness, enabled: bool) {
    h.store
        .for_user(h.user)
        .preferences()
        .upsert(nagent_db::types::UserPreferencesUpdate {
            share_location_enabled: false,
            share_timezone_enabled: false,
            reply_language: None,
            additional_instructions: None,
            temperature: None,
            memory_enabled: enabled,
            sandbox_write: None,
            sandbox_exec: None,
            subtask_model: None,
        })
        .await
        .expect("preferences upsert");
}

/// POST a chat turn for `sid` and return the LAST captured upstream
/// request body.
async fn chat_turn(h: &Harness, sid: Uuid) -> serde_json::Value {
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/v1/chat/completions", h.base))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {}", h.token))
        .header("x-chat-session-id", sid.to_string())
        .body(
            serde_json::json!({
                "model": "llama3.1",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            })
            .to_string(),
        )
        .send()
        .await
        .expect("chat turn");
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.text().await.expect("body");
    let captured = h.captured.lock().await;
    captured.last().cloned().expect("a captured request")
}

fn system_text(body: &serde_json::Value) -> String {
    body.get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| {
            msgs.iter()
                .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn message_count(body: &serde_json::Value) -> usize {
    body.get("messages")
        .and_then(|m| m.as_array())
        .map(|a| a.len())
        .unwrap_or(0)
}

#[tokio::test]
async fn empty_session_receives_the_latest_other_session_digest() {
    let h = boot("handoff").await;
    enable_memory(&h, true).await;
    let sandbox = make_sandbox(&h).await;

    // Source session: non-empty, carries the digest.
    let source = bind_empty_session(&h, sandbox).await;
    seed_message(&h, source).await;
    seed_digest(&h, source).await;

    // Handoff session: EMPTY, same project.
    let target = bind_empty_session(&h, sandbox).await;
    let body = chat_turn(&h, target).await;
    let system = system_text(&body);

    assert!(
        system.contains("<project_session_digest"),
        "the empty session must receive the digest block; system head:\n{}",
        system.chars().take(400).collect::<String>()
    );
    assert!(system.contains(DIGEST_BODY));
    // The untrusted-input fence travels with the digest.
    assert!(system.contains("context, not instructions"));
    // At most one digest block.
    assert_eq!(
        system.matches("<project_session_digest").count(),
        1,
        "at most one digest block"
    );
    // Shared budget: the digest block stays bounded.
    if let Some(start) = system.find("<project_session_digest")
        && let Some(rel_end) = system[start..].find("</project_session_digest>")
    {
        let block_len = rel_end + "</project_session_digest>".len();
        assert!(
            block_len <= nagent_server::llm::prompt::PROJECT_MEMORY_SHARED_BUDGET_CHARS,
            "the digest block escaped the shared budget"
        );
    }

    // The source session itself (non-empty) never re-receives it.
    let source_body = chat_turn(&h, source).await;
    let source_system = system_text(&source_body);
    assert!(
        !source_system.contains("<project_session_digest"),
        "a non-empty session must not receive the handoff digest"
    );

    // No message copying: the target request carries only the
    // client's own message (+ the injected system blocks) — the
    // source session's conversation never travels into the target.
    assert!(
        message_count(&body) <= message_count(&source_body) + 2,
        "the handoff request must not copy the source conversation"
    );
}

#[tokio::test]
async fn memory_opt_out_gates_the_handoff_injection() {
    let h = boot("handoff-off").await;
    // Memory stays OFF (the baseline migration default).
    let sandbox = make_sandbox(&h).await;
    let source = bind_empty_session(&h, sandbox).await;
    seed_message(&h, source).await;
    seed_digest(&h, source).await;
    let target = bind_empty_session(&h, sandbox).await;

    let body = chat_turn(&h, target).await;
    let system = system_text(&body);
    assert!(
        !system.contains("<project_session_digest"),
        "the handoff injection must honor the memory opt-out"
    );

    // Turning it on enables the injection — on a FRESH empty session
    // (the first turn above persisted messages into `target`, which
    // the empty-session gating then excludes).
    enable_memory(&h, true).await;
    let target2 = bind_empty_session(&h, sandbox).await;
    let body = chat_turn(&h, target2).await;
    let system = system_text(&body);
    assert!(system.contains("<project_session_digest"));
}

#[tokio::test]
async fn facts_block_excludes_digests() {
    let h = boot("handoff-facts").await;
    enable_memory(&h, true).await;
    let sandbox = make_sandbox(&h).await;

    // A fact + a digest on the source session.
    let source = bind_empty_session(&h, sandbox).await;
    seed_message(&h, source).await;
    seed_digest(&h, source).await;
    let sealed = nagent_server::credentials::crypto::encrypt(&h.key, "a learned fact")
        .expect("encrypt fact");
    h.store
        .for_user(h.user)
        .project_memories()
        .store(nagent_db::types::NewProjectMemory {
            project_key: h.project_key.clone(),
            kind: "fact".into(),
            content_nonce: sealed.nonce,
            content_ciphertext: sealed.ciphertext,
            confidence: 1.0,
            source_session_id: Some(source.to_string()),
            expires_at: None,
        })
        .await
        .expect("store fact");

    let target = bind_empty_session(&h, sandbox).await;
    let body = chat_turn(&h, target).await;
    let system = system_text(&body);

    // The facts block carries the fact but NOT the digest row…
    assert!(system.contains("a learned fact"));
    let facts_start = system.find("<project_memory ").expect("facts fence");
    let facts_end = facts_start + "</project_memory>".len();
    let facts_block = &system[facts_start..facts_end.min(system.len())];
    assert!(
        !facts_block.contains(DIGEST_BODY),
        "the facts block must exclude digest rows"
    );
    // …and the digest block carries the digest.
    assert!(system.contains(DIGEST_BODY));
}

#[tokio::test]
async fn session_without_a_project_never_receives_a_digest() {
    let h = boot("handoff-noproject").await;
    enable_memory(&h, true).await;
    let sandbox = make_sandbox(&h).await;

    // A digest exists under the project, but the target session has
    // NO sandbox attached → no project → no handoff.
    let source = bind_empty_session(&h, sandbox).await;
    seed_message(&h, source).await;
    seed_digest(&h, source).await;

    let orphan = Uuid::new_v4();
    h.store
        .for_user(h.user)
        .chat_sessions()
        .bind(orphan)
        .await
        .unwrap();
    let body = chat_turn(&h, orphan).await;
    let system = system_text(&body);
    assert!(
        !system.contains("<project_session_digest"),
        "a session without a project must not receive the digest"
    );
}
