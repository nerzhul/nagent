//! `GET /v1/chat/session/:sid/todos` — the session `todo_write`
//! checklist snapshot that hydrates the chat todo strip and the
//! inline checklist cards (consolidated plan P1-8, phase 4).
//!
//! Coverage: auth gating, the `(user, session)` binding check (a
//! foreign session is an indistinguishable 404), the empty-store
//! shape (server restart / no list yet → empty `items`, never an
//! error), and the round trip of a seeded list through the store the
//! `todo_write` agent writes.

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use nagent_agents::agents::todo_store::{TodoItem, TodoPriority, TodoStatus, TodoStore};
use nagent_server::config::{AuthBackendKind, AuthDbConfig};
use nagent_server::http::build_router;
use tokio::net::TcpListener;
use uuid::Uuid;

struct Harness {
    base: String,
    token: String,
    user: Uuid,
    todos: Arc<TodoStore>,
}

struct Peer {
    token: String,
}

async fn boot(tag: &str) -> (Harness, Peer) {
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
    let email = format!("{tag}@example.com");
    let user = store
        .admin()
        .users
        .create(&email, "Todos", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = store
        .admin()
        .sessions
        .create(user, Duration::from_secs(3600), None, None)
        .await
        .expect("create auth session");

    let peer_email = format!("{tag}-peer@example.com");
    let peer_user = store
        .admin()
        .users
        .create(&peer_email, "Peer", "local", Some(b"hash"))
        .await
        .expect("create peer user");
    let peer_session = store
        .admin()
        .sessions
        .create(peer_user, Duration::from_secs(3600), None, None)
        .await
        .expect("create peer auth session");

    let todos = Arc::new(TodoStore::new());
    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    let mut builder = nagent_server::testing::app_state();
    let cfg = Arc::make_mut(&mut builder.config);
    cfg.auth = store_cfg;
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .with_todo_store(Arc::clone(&todos))
        .build();

    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (
        Harness {
            base: format!("http://{addr}"),
            token: session.plaintext_token.expect("session token"),
            user,
            todos,
        },
        Peer {
            token: peer_session.plaintext_token.expect("peer token"),
        },
    )
}

async fn mint_session(h: &Harness) -> String {
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/chat/session", h.base))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn todos_round_trip_through_the_store() {
    let (h, _peer) = boot("todos_rt").await;
    let client = reqwest::Client::new();
    let sid = mint_session(&h).await;

    // Empty store: empty items, never an error.
    let resp = client
        .get(format!("{}/v1/chat/session/{}/todos", h.base, sid))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.json::<serde_json::Value>().await.unwrap();
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(body["data"]["progress"], "0/0 completed");

    // Seed the same store the `todo_write` agent writes.
    h.todos.write(
        h.user,
        Uuid::parse_str(&sid).unwrap(),
        vec![
            TodoItem {
                content: "Lire le projet".into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::High,
            },
            TodoItem {
                content: "Mettre à jour les plans".into(),
                status: TodoStatus::InProgress,
                priority: TodoPriority::High,
            },
        ],
    );

    let resp = client
        .get(format!("{}/v1/chat/session/{}/todos", h.base, sid))
        .bearer_auth(&h.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.json::<serde_json::Value>().await.unwrap();
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["content"], "Lire le projet");
    assert_eq!(items[0]["status"], "completed");
    assert_eq!(items[1]["status"], "in_progress");
    assert_eq!(body["data"]["progress"], "1/2 completed");
}

#[tokio::test]
async fn foreign_session_is_indistinguishable_forbidden() {
    let (h, peer) = boot("todos_cross").await;
    let client = reqwest::Client::new();
    let sid = mint_session(&h).await;

    let resp = client
        .get(format!("{}/v1/chat/session/{}/todos", h.base, sid))
        .bearer_auth(&peer.token)
        .send()
        .await
        .unwrap();
    // Same indistinguishable shape as every other session-bound
    // route: `touch_and_verify` returns 403 for both a foreign and
    // an unknown session id.
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unauthenticated_is_401() {
    let (h, _peer) = boot("todos_auth").await;
    let client = reqwest::Client::new();
    let sid = mint_session(&h).await;
    let resp = client
        .get(format!("{}/v1/chat/session/{}/todos", h.base, sid))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
