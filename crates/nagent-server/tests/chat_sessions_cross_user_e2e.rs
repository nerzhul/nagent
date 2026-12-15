//! Cross-user read protection for the chat-session routes (plan
//! 1796922474025 phase 0): at connect time a user must never be able to
//! read or mutate another user's current session. Every route
//! re-verifies the `(user, session)` binding (`verify_session` →
//! `touch_and_verify`, SQL `WHERE id = ? AND user_id = ?`); a foreign
//! or missing session answers an indistinguishable `403 "forbidden"`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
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
    app: axum::Router,
    bearer_a: String,
    bearer_b: String,
    csrf_a: String,
    csrf_b: String,
}

async fn boot() -> Harness {
    let store = temp_store("chat_xuser_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-xuser@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-xuser@example.com", "B", "local", Some(b"hash"))
        .await
        .expect("create user B");
    let session_a = store
        .admin()
        .sessions
        .create(user_a, Duration::from_secs(3600), None, None)
        .await
        .expect("session A");
    let session_b = store
        .admin()
        .sessions
        .create(user_b, Duration::from_secs(3600), None, None)
        .await
        .expect("session B");
    let bearer_a = format!(
        "Bearer {}",
        session_a.plaintext_token.clone().expect("token A")
    );
    let bearer_b = format!(
        "Bearer {}",
        session_b.plaintext_token.clone().expect("token B")
    );

    let mut builder = nagent_server::testing::app_state();
    Arc::make_mut(&mut builder.config).auth.enabled = true;
    Arc::make_mut(&mut builder.config).auth.backends =
        vec![nagent_server::config::AuthBackendKind::Local];
    Arc::make_mut(&mut builder.config).auth.public_url = "https://example.com".into();
    Arc::make_mut(&mut builder.config).auth.db = nagent_server::config::AuthDbConfig {
        backend: "sqlite".into(),
        url: format!(
            "sqlite://file:chat_xuser_app_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        ),
        max_connections: 1,
        auto_migrate: true,
    };

    let sessions = nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions);
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .build();
    let auth_state = state.auth.as_ref().expect("auth wired").clone();
    let auth_layer = axum::middleware::from_fn_with_state(
        auth_state,
        nagent_server::auth::middleware::require_auth_middleware,
    );
    let app = nagent_server::documents::routes::build_chat_session_router(state.clone())
        .layer(auth_layer)
        .with_state(state);

    Harness {
        app,
        bearer_a,
        bearer_b,
        csrf_a: session_a.csrf_token.clone(),
        csrf_b: session_b.csrf_token.clone(),
    }
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    csrf: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    if let Some(b) = bearer {
        builder = builder.header(axum::http::header::AUTHORIZATION, b);
    }
    if let Some(t) = csrf {
        builder = builder.header("x-csrf-token", t);
    }
    let payload = match body {
        Some(v) => {
            builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = h
        .app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn mint_session(h: &Harness, bearer: &str, csrf: &str) -> Uuid {
    let (status, body) = call(
        h,
        "POST",
        "/v1/chat/session",
        Some(bearer),
        Some(csrf),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mint failed: {body}");
    serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn foreign_session_reads_and_writes_are_indistinguishable_403() {
    let h = boot().await;

    // User A connects: mints a session and appends a message.
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let (status, body) = call(
        &h,
        "POST",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "role": "user", "content": "secret-of-A" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "append failed: {body}");
    let mid_a: Uuid = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // User B tries every read/write path against A's session: all must
    // be 403 with a body that does not leak A's content.
    let attacks: Vec<(&str, String, Option<serde_json::Value>)> = vec![
        ("GET", format!("/v1/chat/session/{sid_a}/messages"), None),
        (
            "POST",
            format!("/v1/chat/session/{sid_a}/messages"),
            Some(serde_json::json!({ "role": "user", "content": "injected-by-B" })),
        ),
        (
            "PATCH",
            format!("/v1/chat/session/{sid_a}/messages/{mid_a}"),
            Some(serde_json::json!({ "content": "overwritten-by-B", "version": 1 })),
        ),
        (
            "DELETE",
            format!("/v1/chat/session/{sid_a}/messages/{mid_a}"),
            None,
        ),
        (
            "POST",
            format!("/v1/chat/session/{sid_a}/fork"),
            Some(serde_json::json!({ "up_to_message_id": null })),
        ),
        ("POST", format!("/v1/chat/session/{sid_a}/regenerate"), None),
    ];
    for (method, uri, body) in &attacks {
        let (status, text) = call(
            &h,
            method,
            uri,
            Some(&h.bearer_b),
            Some(&h.csrf_b),
            body.clone(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{method} {uri} -> {status}: {text}"
        );
        assert!(
            !text.contains("secret-of-A"),
            "cross-user content leak in {method} {uri}: {text}"
        );
    }

    // A missing session and a foreign session are indistinguishable.
    let ghost = Uuid::new_v4();
    let (st_ghost, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{ghost}/messages"),
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    let (st_foreign, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(st_ghost, st_foreign);

    // Unauthenticated callers get 401, not a session.
    let (status, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // User B's own session works and shows only B's messages.
    let sid_b = mint_session(&h, &h.bearer_b, &h.csrf_b).await;
    let (status, _) = call(
        &h,
        "POST",
        &format!("/v1/chat/session/{sid_b}/messages"),
        Some(&h.bearer_b),
        Some(&h.csrf_b),
        Some(serde_json::json!({ "role": "user", "content": "hello-B" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_b}/messages"),
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("hello-B"), "own message missing: {body}");
    assert!(!body.contains("secret-of-A"), "cross-user leak: {body}");
}

#[tokio::test]
async fn session_list_is_per_user_and_append_is_idempotent_on_client_id() {
    let h = boot().await;

    // A mints a session and appends the same client-minted id twice:
    // both calls succeed, the row is not duplicated.
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let mid = Uuid::new_v4();
    for _ in 0..2 {
        let (status, body) = call(
            &h,
            "POST",
            &format!("/v1/chat/session/{sid_a}/messages"),
            Some(&h.bearer_a),
            Some(&h.csrf_a),
            Some(serde_json::json!({
                "id": mid,
                "role": "user",
                "content": "hello-once",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "append failed: {body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
                .as_str()
                .unwrap(),
            mid.to_string()
        );
    }
    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let data = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        data.len(),
        1,
        "idempotent append duplicated the row: {body}"
    );

    // The session list is per-user: A sees sid_a, never B's session.
    let sid_b = mint_session(&h, &h.bearer_b, &h.csrf_b).await;
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(&sid_a.to_string()),
        "own session missing: {body}"
    );
    assert!(
        !body.contains(&sid_b.to_string()),
        "cross-user leak in list: {body}"
    );
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&sid_b.to_string()));
    assert!(
        !body.contains(&sid_a.to_string()),
        "cross-user leak in list: {body}"
    );

    // Unauthenticated list is rejected.
    let (status, _) = call(&h, "GET", "/v1/chat/sessions", None, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rename_title_is_validated_scoped_and_listed() {
    let h = boot().await;
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;

    // Fresh session lists with an empty title (migration 0028).
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entry = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_str() == Some(&sid_a.to_string()))
        .cloned()
        .expect("own session listed");
    assert_eq!(entry["title"].as_str(), Some(""), "default title: {body}");

    // Happy path: 204 and the title shows up in the list.
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{sid_a}/title"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "title": "  My chat  " })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "rename failed: {body}");
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert!(body.contains("My chat"), "title not persisted: {body}");
    assert!(!body.contains("  My chat  "), "title not trimmed: {body}");

    // Validation: empty and over-long titles are 400.
    for bad in [
        serde_json::json!({ "title": "   " }),
        serde_json::json!({ "title": "x".repeat(201) }),
    ] {
        let (status, _) = call(
            &h,
            "PATCH",
            &format!("/v1/chat/session/{sid_a}/title"),
            Some(&h.bearer_a),
            Some(&h.csrf_a),
            Some(bad),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // Foreign or unknown session: indistinguishable 404, title untouched.
    let sid_b = mint_session(&h, &h.bearer_b, &h.csrf_b).await;
    for target in [sid_a, Uuid::new_v4()] {
        let (status, _) = call(
            &h,
            "PATCH",
            &format!("/v1/chat/session/{target}/title"),
            Some(&h.bearer_b),
            Some(&h.csrf_b),
            Some(serde_json::json!({ "title": "hijacked" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "target {target}");
    }
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert!(body.contains("My chat") && !body.contains("hijacked"));
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert!(!body.contains("hijacked"));
    let _ = sid_b;
}

#[tokio::test]
async fn delete_session_is_scoped_and_removes_messages() {
    let h = boot().await;
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let (status, body) = call(
        &h,
        "POST",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "role": "user", "content": "to-be-deleted" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "append failed: {body}");

    // A foreign user cannot delete A's session: 404, session survives.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/v1/chat/session/{sid_a}"),
        Some(&h.bearer_b),
        Some(&h.csrf_b),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "session survived B's delete: {body}"
    );
    assert!(body.contains("to-be-deleted"));

    // Owner delete: 204, then the session is gone from the list and
    // its messages are no longer readable; a second delete is 404.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/v1/chat/session/{sid_a}"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !body.contains(&sid_a.to_string()),
        "deleted session still listed: {body}"
    );
    let (status, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK, "deleted session still readable");
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/v1/chat/session/{sid_a}"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // B's own session is untouched by A's delete.
    let sid_b = mint_session(&h, &h.bearer_b, &h.csrf_b).await;
    let (status, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_b}/messages"),
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// X1 (consolidated plan §3.2, migration 0040): the archive flag is
/// a sidebar grouping — archiving hides the session from the default
/// list, keeps messages + binding intact, is scoped per user, and is
/// reversible.
#[tokio::test]
async fn archive_session_is_scoped_keeps_messages_and_reverses() {
    let h = boot().await;
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{sid_a}/title"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "title": "archive-me" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "rename failed: {body}");

    // Archive: 204, then the session drops out of the default list
    // and shows `archived: true` with `include_archived=true`.
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{sid_a}/archive"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "archived": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "archive failed: {body}");

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !body.contains(&sid_a.to_string()),
        "archived session still in default list: {body}"
    );

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?include_archived=true",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entry = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_str() == Some(&sid_a.to_string()))
        .cloned()
        .expect("own session listed with include_archived");
    assert_eq!(entry["archived"].as_bool(), Some(true), "entry: {body}");

    // Archive ≠ delete: messages stay readable and the session
    // binding survives (append still works on an archived session).
    let (status, body) = call(
        &h,
        "POST",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "role": "user", "content": "still here" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "append to archived session: {body}"
    );
    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages"),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("still here"));

    // Foreign user: indistinguishable 404, A's flag untouched.
    let (status, _) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{sid_a}/archive"),
        Some(&h.bearer_b),
        Some(&h.csrf_b),
        Some(serde_json::json!({ "archived": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?include_archived=true",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    let entry = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_str() == Some(&sid_a.to_string()))
        .cloned()
        .expect("own session still listed");
    assert_eq!(
        entry["archived"].as_bool(),
        Some(true),
        "flag hijacked: {body}"
    );

    // Unknown session: 404.
    let (status, _) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{}/archive", Uuid::new_v4()),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "archived": true })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Un-archive: back in the default list.
    let (status, body) = call(
        &h,
        "PATCH",
        &format!("/v1/chat/session/{sid_a}/archive"),
        Some(&h.bearer_a),
        Some(&h.csrf_a),
        Some(serde_json::json!({ "archived": false })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "unarchive failed: {body}");
    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains(&sid_a.to_string()),
        "unarchived session missing: {body}"
    );
}

/// X1: `GET /v1/chat/sessions?q=` filters by title, case-insensitively,
/// with LIKE metacharacters escaped (literal match only).
#[tokio::test]
async fn session_list_search_is_case_insensitive_and_escapes_like() {
    let h = boot().await;
    let sid_alpha = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    let sid_wild = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    for (sid, title) in [(sid_alpha, "Alpha project"), (sid_wild, "axb literal")] {
        let (status, body) = call(
            &h,
            "PATCH",
            &format!("/v1/chat/session/{sid}/title"),
            Some(&h.bearer_a),
            Some(&h.csrf_a),
            Some(serde_json::json!({ "title": title })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "rename failed: {body}");
    }

    let (status, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?q=ALPHA",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("Alpha project"),
        "case-insensitive miss: {body}"
    );
    assert!(!body.contains("axb literal"), "wildcard leak: {body}");

    // `_` is escaped: searching "a_b" must not match "axb".
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?q=a_b",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert!(
        !body.contains("axb literal"),
        "underscore not escaped: {body}"
    );

    // `%` is escaped: searching "100%" matches nothing here.
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?q=%25",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    let data = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(data.is_empty(), "percent not escaped: {body}");

    // Empty / whitespace q behaves like no filter.
    let (_, body) = call(
        &h,
        "GET",
        "/v1/chat/sessions?q=%20%20",
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert!(body.contains("Alpha project") && body.contains("axb literal"));
}

/// X1: `GET /v1/chat/session/:sid/messages?q=` searches message
/// content, case-insensitively, newest first; foreign sessions get
/// today's 403 shape.
#[tokio::test]
async fn message_search_is_scoped_and_case_insensitive() {
    let h = boot().await;
    let sid_a = mint_session(&h, &h.bearer_a, &h.csrf_a).await;
    for content in ["hello world", "goodbye moon", "HELLO again"] {
        let (status, body) = call(
            &h,
            "POST",
            &format!("/v1/chat/session/{sid_a}/messages"),
            Some(&h.bearer_a),
            Some(&h.csrf_a),
            Some(serde_json::json!({ "role": "user", "content": content })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "append failed: {body}");
    }

    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages?q=hello"),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let data = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .cloned()
        .expect("data array");
    assert_eq!(data.len(), 2, "expected 2 matches: {body}");
    // Newest first: "HELLO again" was appended last.
    assert_eq!(data[0]["content"].as_str(), Some("HELLO again"));
    assert_eq!(data[1]["content"].as_str(), Some("hello world"));

    // Foreign session: the session-binding gate answers before the
    // search runs (same 403 shape as every other per-session route).
    let (status, _) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages?q=hello"),
        Some(&h.bearer_b),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Empty q falls back to the full list.
    let (status, body) = call(
        &h,
        "GET",
        &format!("/v1/chat/session/{sid_a}/messages?q="),
        Some(&h.bearer_a),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let data = serde_json::from_str::<serde_json::Value>(&body).unwrap()["data"]
        .as_array()
        .cloned()
        .expect("data array");
    assert_eq!(data.len(), 3, "empty q must list everything: {body}");
}
