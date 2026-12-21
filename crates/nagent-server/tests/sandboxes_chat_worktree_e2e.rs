//! End-to-end tests for chat-session worktrees: `POST/GET/DELETE /api/sandboxes/{id}/chat-worktrees[/{session_id}]`
//! create / list / remove the per-session worktree
//! (`<root>/worktrees/<session_id>` on `nagent/chat-<session>`), the
//! `local_git_worktree` service path (create/list/remove through the
//! same service the tool calls), the session-delete cascade, and the
//! cross-user 404 posture. The git fixtures are real local repos
//! created with the git CLI under `<base>/<user>/<sandbox>/git`; no
//! network, no credential (AGENTS.md §6).

use std::path::{Path, PathBuf};
use std::process::Command;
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
    base_dir: PathBuf,
    store: nagent_db::Db,
    user_a: Uuid,
    user_b: Uuid,
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_chat_worktree_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-cwt@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-cwt@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-cwt-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).expect("base_dir");

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:sandboxes_chat_worktree_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
    }
    let sessions =
        nagent_server::chat::sessions::ChatSessions::new(store.admin().chat_sessions.clone());
    let state = builder
        .with_auth(store.clone())
        .with_chat_sessions(sessions)
        .build();
    let app = nagent_server::http::build_router(state).layer(axum::Extension(
        axum::extract::ConnectInfo::<std::net::SocketAddr>(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))),
    ));
    Harness {
        app,
        bearer_a,
        bearer_b,
        base_dir,
        store,
        user_a,
        user_b,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

async fn call(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: &str,
) -> (StatusCode, String) {
    let mut builder = HttpRequest::builder().method(method).uri(uri);
    builder = builder.header(axum::http::header::AUTHORIZATION, bearer);
    if body.is_some() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, "application/json");
    }
    let resp = h
        .app
        .clone()
        .oneshot(
            builder
                .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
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

async fn call_json(
    h: &Harness,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    bearer: &str,
) -> (StatusCode, serde_json::Value) {
    let (status, text) = call(h, method, uri, body, bearer).await;
    let v = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    (status, v)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("-c")
        .arg("user.email=e2e@example.com")
        .arg("-c")
        .arg("user.name=E2E")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("init.defaultBranch=main")
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Build `<root>/git/<dest>` with one commit; returns its sha.
fn make_repo(root: &Path, dest: &str) -> String {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);
    git(&repo, &["rev-parse", "HEAD"])
}

async fn create_sandbox(h: &Harness, name: &str) -> (Uuid, PathBuf) {
    let (status, body) = call_json(
        h,
        "POST",
        "/api/sandboxes",
        Some(serde_json::json!({ "name": name })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create sandbox: {body}");
    let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
    let root = h
        .base_dir
        .join(body["root"].as_str().expect("root in response"));
    (id, root)
}

/// Bind a chat session to `user` and attach `sandbox_id` (the DB
/// layer is the same one `PATCH /v1/chat/session/{sid}` drives).
async fn bind_chat_session(h: &Harness, user: Uuid, sandbox_id: Option<Uuid>) -> Uuid {
    let sid = Uuid::new_v4();
    let scoped = h.store.for_user(user).chat_sessions();
    scoped.bind(sid).await.expect("bind chat session");
    scoped
        .set_sandbox(&sid.to_string(), sandbox_id)
        .await
        .expect("attach sandbox");
    sid
}

#[tokio::test]
async fn chat_worktree_lifecycle_over_http() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt").await;
    let base_sha = make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    // Create via the route.
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {body}");
    assert_eq!(body["dest"], "fixture", "{body}");
    assert_eq!(body["path"], format!("worktrees/{session}"), "{body}");
    assert_eq!(
        body["branch"],
        format!("nagent/chat-{}", session.simple()),
        "{body}"
    );

    // The sandbox list carries the worktree counts the welcome widget
    // sums (plan: welcome counter widget).
    let (status, list) = call_json(&h, "GET", "/api/sandboxes", None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"].as_str() == Some(sb_id.to_string().as_str()))
        .expect("sandbox row");
    assert_eq!(row["chat_worktrees"], 1, "{row}");
    assert_eq!(row["run_worktrees"], 0, "{row}");

    // The worktree exists on disk, on its own local branch, at the
    // clone HEAD.
    let wt = root.join("worktrees").join(session.to_string());
    assert!(wt.join(".git").exists(), "worktree .git file missing");
    assert_eq!(
        git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("nagent/chat-{}", session.simple())
    );
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), base_sha);

    // A commit inside the worktree is the agent's normal workflow:
    // the local_* tools work there like any directory (they are
    // confined to the sandbox root, which contains it).
    std::fs::write(wt.join("file.txt"), "one\ntwo\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "c2"]);

    // The list shows dest/path/branch/head/size; a committed change
    // moves the head but leaves the worktree clean.
    let (status, wts) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{wts}");
    assert_eq!(wts["count"], 1, "{wts}");
    assert_eq!(wts["data"][0]["session_id"], session.to_string(), "{wts}");
    assert_eq!(wts["data"][0]["dest"], "fixture", "{wts}");
    assert_eq!(
        wts["data"][0]["path"],
        format!("worktrees/{session}"),
        "{wts}"
    );
    assert_eq!(
        wts["data"][0]["branch"],
        format!("nagent/chat-{}", session.simple()),
        "{wts}"
    );
    assert!(wts["data"][0]["head"].is_string(), "{wts}");
    assert_ne!(
        wts["data"][0]["head"].as_str().unwrap(),
        &base_sha[..12],
        "the commit must move the worktree head"
    );
    assert_eq!(wts["data"][0]["dirty"], false, "{wts}");
    assert!(wts["data"][0]["size_bytes"].is_number(), "{wts}");

    // An uncommitted change flips the dirty flag.
    std::fs::write(wt.join("scratch.txt"), "wip\n").unwrap();
    let (status, wts) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{wts}");
    assert_eq!(wts["data"][0]["dirty"], true, "{wts}");

    // A second create for the same session is a 409.
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "second create: {body}");

    // An unknown dest is a 400 (checked on a fresh session — the
    // conflict guard above runs first for a session that already
    // has a worktree).
    let other_session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": other_session, "dest": "../escape" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Cross-user: indistinguishable 404 everywhere.
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Remove clears the directory and the binding row.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!wt.exists(), "worktree directory must be gone");
    let row = h
        .store
        .for_user(h.user_a)
        .chat_sessions()
        .get_worktree(&session.to_string())
        .await
        .unwrap();
    assert_eq!(row, None, "the binding row must be cleared");

    // Removing again is a 404 (no binding).
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Re-create after removal works (one worktree per session, but
    // the slot is free again).
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "re-create: {body}");
}

#[tokio::test]
async fn chat_worktree_requires_a_sandbox_and_a_bound_session() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt2").await;
    make_repo(&root, "fixture");

    // A session with no sandbox attached is a 400.
    let no_sandbox = bind_chat_session(&h, h.user_a, None).await;
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": no_sandbox, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A foreign user's session bound to their own sandbox is a 404
    // (indistinguishable from "no such session").
    let foreign = bind_chat_session(&h, h.user_b, Some(sb_id)).await;
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": foreign, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn chat_worktree_service_path_matches_the_tool_surface() {
    // the `local_git_worktree` tool
    // goes through the same service functions — exercised here
    // directly (the tool loop needs a full LLM mock, which the
    // HTTP route tests above already cover end to end).
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt3").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let sb_state = {
        // The harness built the state; rebuild the same sub-state
        // for the direct service calls.
        let cfg = nagent_server::config::SandboxesConfig {
            enabled: true,
            base_dir: Some(h.base_dir.clone()),
            ..Default::default()
        };
        nagent_server::sandboxes::build_sandboxes_state(
            &cfg,
            h.store.clone(),
            None,
            &nagent_agents::GithubAgentConfig::default(),
        )
        .expect("sandboxes state")
    };

    let created = nagent_server::sandboxes::chat_worktree::tool_create(
        &h.store, &sb_state, h.user_a, session, "fixture", None,
    )
    .await
    .expect("tool create");
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(created["dest"], "fixture", "{created}");
    assert_eq!(
        created["branch"],
        format!("nagent/chat-{}", session.simple()),
        "{created}"
    );

    let listed =
        nagent_server::sandboxes::chat_worktree::tool_list(&h.store, &sb_state, h.user_a, session)
            .await
            .expect("tool list");
    assert_eq!(listed["repos"][0]["dest"], "fixture", "{listed}");
    assert_eq!(listed["current"]["dest"], "fixture", "{listed}");

    let removed = nagent_server::sandboxes::chat_worktree::tool_remove(
        &h.store, &sb_state, h.user_a, session,
    )
    .await
    .expect("tool remove");
    assert_eq!(removed["removed"], true, "{removed}");
    assert!(!root.join("worktrees").join(session.to_string()).exists());
}

#[tokio::test]
async fn chat_worktree_diff_shows_session_changes_against_creation_commit() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-diff").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let wt = root.join("worktrees").join(session.to_string());

    // A clean worktree diffs to nothing.
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/diff"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["files"].as_array().map(|f| f.len()), Some(0), "{body}");

    // Committed + uncommitted changes both show up against the
    // creation commit.
    std::fs::write(wt.join("feature.txt"), "hello\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "feature"]);
    std::fs::write(wt.join("feature.txt"), "hello\nworld\n").unwrap();

    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/diff"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let files = body["files"].as_array().expect("files array");
    assert_eq!(files.len(), 1, "{body}");
    assert_eq!(files[0]["path"], "feature.txt", "{body}");
    assert_eq!(files[0]["status"], "added", "{body}");

    // The patch download works too.
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("GET")
                .uri(format!(
                    "/api/sandboxes/{sb_id}/chat-worktrees/{session}/diff?format=patch"
                ))
                .header(axum::http::header::AUTHORIZATION, &h.bearer_a)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert_eq!(content_type, "application/x-patch");

    // Cross-user probes stay indistinguishable 404s.
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/diff"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A session without a worktree is a 404.
    let no_wt = bind_chat_session(&h, h.user_a, Some(sb_id)).await;
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{no_wt}/diff"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn chat_worktree_sync_rebases_onto_the_advanced_clone() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-sync").await;
    let repo = make_repo(&root, "fixture");
    let _ = repo;
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let wt = root.join("worktrees").join(session.to_string());
    let clone_dir = root.join("git").join("fixture");

    // The session commits on its worktree…
    std::fs::write(wt.join("agent.txt"), "agent work\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "agent work"]);

    // …and the clone moves on with a different commit.
    std::fs::write(clone_dir.join("upstream.txt"), "upstream\n").unwrap();
    git(&clone_dir, &["add", "."]);
    git(&clone_dir, &["commit", "-m", "upstream move"]);

    // Sync (no origin on the fixture → fetch skipped, rebase onto the
    // clone HEAD) replays the agent commit on top.
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/sync"),
        Some(serde_json::json!({})),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["conflict"], false, "{body}");
    assert_eq!(body["fetched"], false, "no origin on the fixture: {body}");
    let log = git(&wt, &["log", "--oneline"]);
    assert!(log.contains("agent work"), "agent commit kept: {log}");
    assert!(
        log.contains("upstream move"),
        "clone commit replayed under it: {log}"
    );

    // A worktree with uncommitted TRACKED changes is refused with an
    // actionable message (untracked files are tolerated by git rebase
    // and must not block the sync).
    std::fs::write(wt.join("file.txt"), "one\nlocal edit\n").unwrap();
    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/sync"),
        Some(serde_json::json!({})),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("uncommitted changes"),
        "actionable message expected: {body}"
    );
}

#[tokio::test]
async fn chat_worktree_sync_stops_on_conflict_for_the_chat_to_fix() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-conflict").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let wt = root.join("worktrees").join(session.to_string());
    let clone_dir = root.join("git").join("fixture");

    // Both sides change the same line differently.
    std::fs::write(wt.join("file.txt"), "one\nTWO-agent\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "agent line"]);
    std::fs::write(clone_dir.join("file.txt"), "one\nTWO-upstream\n").unwrap();
    git(&clone_dir, &["add", "."]);
    git(&clone_dir, &["commit", "-m", "upstream line"]);

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/sync"),
        Some(serde_json::json!({})),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["conflict"], true, "{body}");
    let files = body["conflicted_files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "{body}");
    assert_eq!(files[0], "file.txt", "{body}");
    assert!(
        body["message"].as_str().unwrap().contains("chat session"),
        "the message must point at the chat fix: {body}"
    );

    // The rebase is left stopped in the worktree (the chat session
    // resolves it there): git reports an ongoing rebase.
    let st = git(&wt, &["status"]);
    assert!(st.contains("rebase in progress"), "got: {st}");
}

#[tokio::test]
async fn chat_worktree_checkpoints_round_trip_and_restore() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-cp").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let wt = root.join("worktrees").join(session.to_string());

    // A clean worktree yields no checkpoint (no empty commits).
    assert_eq!(
        nagent_server::sandboxes::checkpoints::checkpoint_worktree(&wt, 0)
            .await
            .unwrap(),
        None
    );

    // First write round → checkpoint 1.
    std::fs::write(wt.join("a.txt"), "one\n").unwrap();
    let sha1 = nagent_server::sandboxes::checkpoints::checkpoint_worktree(&wt, 1)
        .await
        .unwrap()
        .expect("checkpoint 1");

    // Second write round → checkpoint 2, then a destructive change.
    std::fs::write(wt.join("b.txt"), "two\n").unwrap();
    let sha2 = nagent_server::sandboxes::checkpoints::checkpoint_worktree(&wt, 2)
        .await
        .unwrap()
        .expect("checkpoint 2");
    std::fs::write(wt.join("a.txt"), "broken\n").unwrap();

    // The list shows both checkpoints, newest first.
    let list = nagent_server::sandboxes::checkpoints::list_checkpoints(&wt)
        .await
        .unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].sha, sha2, "newest first");
    assert_eq!(list[1].sha, sha1);
    assert_eq!(list[0].message, "round 2");

    // Restoring checkpoint 1 rewinds the worktree to its state.
    nagent_server::sandboxes::checkpoints::restore_checkpoint(&wt, &sha1)
        .await
        .expect("restore");
    assert_eq!(
        std::fs::read_to_string(wt.join("a.txt")).unwrap(),
        "one\n",
        "the restore must rewind a.txt"
    );
    assert!(
        !wt.join("b.txt").exists(),
        "the restore must drop b.txt (created after the checkpoint)"
    );

    // The HTTP surface lists the remaining checkpoint and restores it.
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/checkpoints"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = body["data"].as_array().expect("data");
    assert_eq!(data.len(), 1, "{body}");

    std::fs::write(wt.join("c.txt"), "three\n").unwrap();
    nagent_server::sandboxes::checkpoints::checkpoint_worktree(&wt, 3)
        .await
        .unwrap()
        .expect("checkpoint 3");
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/checkpoints/restore"),
        Some(serde_json::json!({ "sha": sha1 })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!wt.join("c.txt").exists(), "restore rewound c.txt");

    // Restoring an unknown sha is a 400, and a cross-user probe 404s.
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/checkpoints/restore"),
        Some(serde_json::json!({ "sha": "0000000000000000000000000000000000000000" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/checkpoints"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_the_chat_session_cascades_the_worktree() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt4").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let wt = root.join("worktrees").join(session.to_string());
    assert!(wt.exists());

    // Delete the chat session over HTTP. The session route sits in
    // the origin-guarded subtree, so the state-changing request
    // carries a same-origin `Origin` header (the derived allow-list
    // covers the default loopback bind).
    let resp = h
        .app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("DELETE")
                .uri(format!("/v1/chat/session/{session}"))
                .header(axum::http::header::AUTHORIZATION, &h.bearer_a)
                .header("origin", "http://127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(
        !wt.exists(),
        "the session delete must remove the worktree directory"
    );
}

#[tokio::test]
async fn chat_worktree_commit_over_http() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-commit").await;
    let base_sha = make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {body}");

    let wt = root.join("worktrees").join(session.to_string());
    assert!(wt.exists(), "worktree exists");

    std::fs::write(wt.join("file.txt"), "changed\n").unwrap();
    std::fs::write(wt.join("new_file.txt"), "new\n").unwrap();

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/commit"),
        Some(serde_json::json!({
            "files": ["file.txt", "new_file.txt"],
            "message": "test commit from e2e",
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "commit: {body}");
    assert_eq!(body["ok"], true, "{body}");
    let sha = body["sha"].as_str().expect("sha in response");
    assert_ne!(sha, base_sha, "commit sha differs from base");
    assert_eq!(sha.len(), 40, "sha is a full hex hash");

    let head = git(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(head, sha, "HEAD matches returned sha");

    let log = git(&wt, &["log", "--format=%s", "-1"]);
    assert_eq!(log, "test commit from e2e", "commit message matches");

    let status_output = git(&wt, &["status", "--porcelain"]);
    assert!(
        status_output.is_empty(),
        "working tree clean after commit: {status_output}"
    );
}

#[tokio::test]
async fn chat_worktree_commit_rejects_empty_message() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-commit-err").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/commit"),
        Some(serde_json::json!({
            "files": ["file.txt"],
            "message": "",
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn chat_worktree_commit_rejects_empty_files() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-commit-err2").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/commit"),
        Some(serde_json::json!({
            "files": [],
            "message": "valid message",
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn chat_worktree_commit_rejects_path_traversal() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-commit-err3").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/commit"),
        Some(serde_json::json!({
            "files": ["../escape.txt"],
            "message": "valid message",
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn chat_worktree_commit_cross_user_is_not_found() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt-commit-xuser").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/commit"),
        Some(serde_json::json!({
            "files": ["file.txt"],
            "message": "cross-user attempt",
        })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
