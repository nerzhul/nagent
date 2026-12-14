//! Plan `1797985400000` R4 — the persisted reasoning trace survives a
//! reload: a mock upstream streams `delta.reasoning` frames through a
//! bound chat session, and the assistant row the server persisted
//! afterwards carries the full trace in `chat_messages.reasoning`, so
//! a page reload (which re-reads `GET /v1/chat/session/:sid/messages`)
//! still renders the reasoning pill.
//!
//! Harness mirrors `chat_sessions_cross_user_e2e.rs` (auth-enabled
//! app state, bearer session) + `round_halts.rs` (mock upstream,
//! served router): login is skipped in favour of a pre-created auth
//! session, which is exactly what the browser cookie resolves to.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::post;
use nagent_server::config::{AuthBackendKind, AuthDbConfig, LlmConfig, LlmProvider};
use nagent_server::http::build_router;
use nagent_server::llm::LlmClient;
use tokio::net::TcpListener;
use uuid::Uuid;

/// Two reasoning frames + one content frame + the finish marker. The
/// trace must come back concatenated in order.
const REASONING_UPSTREAM_BODY: &str = concat!(
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning\":\"Je vérifie la recette.\\n\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"Les poires doivent être mûres.\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Voici la recette de tarte aux poires.\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

/// Same turn, but the upstream speaks the vLLM / SGLang / Strata
/// dialect: the thinking trace arrives as `delta.reasoning_content`.
/// The proxy must normalize it to `delta.reasoning` on the wire and
/// accumulate + persist it exactly like the standard field.
const REASONING_CONTENT_UPSTREAM_BODY: &str = concat!(
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"Je vérifie la recette.\\n\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Les poires doivent être mûres.\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Voici la recette de tarte aux poires.\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

async fn spawn_upstream(body: &'static str) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }),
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
}

async fn boot(body: &'static str) -> Harness {
    let store_cfg = nagent_server::config::AuthConfig {
        enabled: true,
        backends: vec![AuthBackendKind::Local],
        public_url: "https://example.com".into(),
        session_ttl_days: 7,
        csrf_header: "x-csrf-token".into(),
        db: AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:chat_reasoning_e2e_{}?mode=memory&cache=shared",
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
        .create("reasoning@example.com", "Reasoning", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create auth session");

    let upstream_url = spawn_upstream(body).await;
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

    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    let state = builder
        .with_auth(store)
        .with_chat_sessions(sessions)
        .with_llm(LlmClient::new(Arc::new(llm_cfg)).expect("llm client"))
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
    }
}

#[tokio::test]
async fn reasoning_trace_survives_a_reload() {
    let h = boot(REASONING_UPSTREAM_BODY).await;
    let client = reqwest::Client::new();

    // Mint the chat session the completions call will bind to.
    let resp = client
        .post(format!("{}/v1/chat/session", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sid: String = resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // One streamed turn with an explicit reasoning level.
    let resp = client
        .post(format!("{}/v1/chat/completions", h.base))
        .bearer_auth(&h.token)
        .header("X-Chat-Session-Id", &sid)
        .json(&serde_json::json!({
            "model": "qwen3:32b",
            "stream": true,
            "messages": [{ "role": "user", "content": "Une recette de tarte aux poires ?" }],
            "reasoning": { "level": "medium" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let stream = resp.text().await.unwrap();
    assert!(
        stream.contains("[DONE]"),
        "the turn must run to completion: {stream}"
    );
    assert!(
        stream.contains("message_saved"),
        "the assistant message must be persisted server-side: {stream}"
    );

    // The reload path: re-read the session history.
    let resp = client
        .get(format!("{}/v1/chat/session/{sid}/messages", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    let messages = body["data"].as_array().expect("data array");

    let user_msg = messages
        .iter()
        .find(|m| m["role"] == "user")
        .expect("user message persisted");
    assert_eq!(
        user_msg["content"], "Une recette de tarte aux poires ?",
        "the user message must round-trip"
    );

    let assistant = messages
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message persisted");
    assert_eq!(
        assistant["content"], "Voici la recette de tarte aux poires.",
        "the visible answer must survive the reload"
    );
    let reasoning = assistant["reasoning"]
        .as_str()
        .expect("the reasoning trace must be persisted for the reload pill");
    assert!(
        reasoning.contains("Je vérifie la recette."),
        "trace fragment 1 missing: {reasoning}"
    );
    assert!(
        reasoning.contains("Les poires doivent être mûres."),
        "trace fragment 2 missing: {reasoning}"
    );
}

#[tokio::test]
async fn dialect_reasoning_content_is_normalized_to_the_openai_field() {
    // Strata / vLLM-style upstream: the trace arrives as
    // `delta.reasoning_content`; the client must see the normalized
    // `delta.reasoning` and the store must carry the same trace.
    let h = boot(REASONING_CONTENT_UPSTREAM_BODY).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{}/v1/chat/session", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let sid: String = resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = client
        .post(format!("{}/v1/chat/completions", h.base))
        .bearer_auth(&h.token)
        .header("X-Chat-Session-Id", &sid)
        .json(&serde_json::json!({
            "model": "qwen3:32b",
            "stream": true,
            "messages": [{ "role": "user", "content": "Une recette ?" }],
            "reasoning": { "level": "medium" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let stream = resp.text().await.unwrap();
    assert!(
        stream.contains("\"reasoning\":\"Je vérifie la recette."),
        "the dialect alias must be rewritten on the wire: {stream}"
    );
    assert!(
        !stream.contains("reasoning_content"),
        "the dialect alias must not leak to the client: {stream}"
    );

    let resp = client
        .get(format!("{}/v1/chat/session/{sid}/messages", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    let assistant = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("assistant message persisted");
    let reasoning = assistant["reasoning"].as_str().expect("persisted trace");
    assert!(reasoning.contains("Je vérifie la recette."), "{reasoning}");
    assert!(
        reasoning.contains("Les poires doivent être mûres."),
        "{reasoning}"
    );
}
