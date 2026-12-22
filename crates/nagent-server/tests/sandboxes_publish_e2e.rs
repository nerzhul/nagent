//! End-to-end tests for the chat-worktree publish pipeline routes:
//! `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish` and
//! `…/publish/resume`. The network steps (fetch / push / PR) need a
//! real https origin + vault token, so these tests cover the
//! deterministic guards that run before them: input validation, the
//! fail-closed origin check (no mutation), the rebase-in-progress
//! guard, the cross-user 404, and the resume state machine. The
//! squash / rebase core is unit-tested in `sandboxes::publish` with
//! real git fixtures; the git fixtures here are real local repos
//! created with the git CLI under `<base>/<user>/<sandbox>/git` — no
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
}

async fn boot() -> Harness {
    let store = temp_store("sandboxes_publish_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-pub@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-pub@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-pub-e2e-{}", Uuid::new_v4()));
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
                "sqlite://file:sandboxes_publish_e2e_app_{}?mode=memory&cache=shared",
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

fn git_allow_fail(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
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
        .expect("git runs")
}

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

/// Boot a sandbox + repo + bound session + chat worktree; returns
/// (sandbox id, session id, worktree dir, clone dir).
async fn worktree_fixture(h: &Harness, tag: &str) -> (Uuid, Uuid, PathBuf, PathBuf) {
    let (sb_id, root) = create_sandbox(h, tag).await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(h, h.user_a, Some(sb_id)).await;
    let (status, body) = call_json(
        h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create worktree: {body}");
    let wt = root.join("worktrees").join(session.to_string());
    let clone_dir = root.join("git").join("fixture");
    (sb_id, session, wt, clone_dir)
}

/// Leave a conflicted rebase stopped in the worktree: both sides
/// edit the same line differently, then the worktree rebases onto
/// the clone's new HEAD.
fn start_conflicted_rebase(wt: &Path, clone_dir: &Path) {
    std::fs::write(wt.join("file.txt"), "one\nTWO-agent\n").unwrap();
    git(wt, &["add", "."]);
    git(wt, &["commit", "-m", "agent line"]);
    std::fs::write(clone_dir.join("file.txt"), "one\nTWO-upstream\n").unwrap();
    git(clone_dir, &["add", "."]);
    git(clone_dir, &["commit", "-m", "upstream line"]);
    let onto = git(clone_dir, &["rev-parse", "HEAD"]);
    let out = git_allow_fail(wt, &["rebase", &onto]);
    assert!(!out.status.success(), "the rebase must conflict");
    assert!(
        git(wt, &["status"]).contains("rebase in progress"),
        "rebase stopped in the worktree"
    );
}

#[tokio::test]
async fn publish_fails_closed_without_origin_and_mutates_nothing() {
    let h = boot().await;
    let (sb_id, session, wt, _clone) = worktree_fixture(&h, "pub-noorigin").await;
    std::fs::write(wt.join("agent.txt"), "work\n").unwrap();
    let head_before = git(&wt, &["rev-parse", "HEAD"]);

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish"),
        Some(serde_json::json!({ "message": "feat: x" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("no origin"), "guidance expected: {body}");

    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        head_before,
        "HEAD untouched"
    );
    let backup = git_allow_fail(
        &wt,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/nagent/pre-publish/{session}"),
        ],
    );
    assert!(
        !backup.status.success(),
        "no backup ref may be created on the fail-closed path"
    );
    assert!(
        !git(&wt, &["status", "--porcelain"]).is_empty(),
        "the uncommitted file stays uncommitted"
    );
}

#[tokio::test]
async fn publish_validates_inputs_before_any_git_work() {
    let h = boot().await;
    let (sb_id, session, _wt, _clone) = worktree_fixture(&h, "pub-inputs").await;
    let url = format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish");

    let (status, body) = call(
        &h,
        "POST",
        &url,
        Some(serde_json::json!({ "message": "   " })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("commit message"), "{body}");

    let (status, body) = call(
        &h,
        "POST",
        &url,
        Some(serde_json::json!({ "message": "feat: x", "branch": "-bad" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = call(
        &h,
        "POST",
        &url,
        Some(serde_json::json!({
            "message": "feat: x",
            "pr_title": "a".repeat(300),
        })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("PR title"), "{body}");
}

#[tokio::test]
async fn publish_refuses_when_a_rebase_is_in_progress() {
    let h = boot().await;
    let (sb_id, session, wt, clone_dir) = worktree_fixture(&h, "pub-rebase").await;
    start_conflicted_rebase(&wt, &clone_dir);

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish"),
        Some(serde_json::json!({ "message": "feat: x" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("rebase is already in progress"), "{body}");
}

#[tokio::test]
async fn publish_cross_user_is_an_indistinguishable_404() {
    let h = boot().await;
    let (sb_id, session, _wt, _clone) = worktree_fixture(&h, "pub-cross").await;

    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish"),
        Some(serde_json::json!({ "message": "feat: x" })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish/resume"),
        Some(serde_json::json!({ "pr_title": "x" })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn resume_without_a_parked_publish_is_refused() {
    let h = boot().await;
    let (sb_id, session, _wt, _clone) = worktree_fixture(&h, "pub-resume-none").await;

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish/resume"),
        Some(serde_json::json!({ "pr_title": "x" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("no publish is parked"), "{body}");
}

#[tokio::test]
async fn resume_refuses_while_conflicts_remain() {
    let h = boot().await;
    let (sb_id, session, wt, clone_dir) = worktree_fixture(&h, "pub-resume-conf").await;
    start_conflicted_rebase(&wt, &clone_dir);
    git(
        &wt,
        &[
            "update-ref",
            &format!("refs/nagent/pre-publish/{session}"),
            "HEAD",
        ],
    );

    let (status, body) = call(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/publish/resume"),
        Some(serde_json::json!({ "pr_title": "x" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("still conflicted"), "{body}");
    assert!(body.contains("file.txt"), "the file is named: {body}");
}
