//! End-to-end tests for the sandbox worktree explorer endpoints
//! (plan 1797927782729): `GET /api/sandboxes/{id}/repos/{dest}/{tree,file,status,numstat}`
//! and the four chat-worktree counterparts — entry ordering, path
//! confinement (`..` / absolute / symlink refused), binary +
//! directory refusal, git status / numstat shapes, cross-user 404
//! posture, and the chat-worktree session binding check. The git
//! fixtures are real local repos created with the git CLI under
//! `<base>/<user>/<sandbox>/git`; no network, no credential
//! (AGENTS.md §6).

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
    store: nagent_db::Db,
    user_a: Uuid,
    user_b: Uuid,
    base_dir: PathBuf,
}

async fn boot() -> Harness {
    let store = temp_store("sandbox_explorer_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-explore@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-explore@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-explorer-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base_dir).expect("base_dir");

    let key = Arc::new(nagent_server::credentials::CredentialsKey::from_bytes(
        [0x2bu8; 32],
    ));
    let resolver =
        nagent_server::credentials::CredentialResolver::new(store.clone(), key.clone(), None, None);

    let mut builder = nagent_server::testing::app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.auth.enabled = true;
        cfg.auth.backends = vec![nagent_server::config::AuthBackendKind::Local];
        cfg.auth.public_url = "https://example.com".into();
        cfg.auth.db = nagent_server::config::AuthDbConfig {
            backend: "sqlite".into(),
            url: format!(
                "sqlite://file:sandbox_explorer_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
    }
    let state = builder
        .with_auth(store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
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
        store,
        user_a,
        user_b,
        base_dir,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

async fn req(app: &axum::Router, bearer: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut b = HttpRequest::builder().method("GET").uri(uri);
    if let Some(bearer) = bearer {
        b = b.header(axum::http::header::AUTHORIZATION, bearer);
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn post_json(
    app: &axum::Router,
    bearer: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri(uri)
                .header(axum::http::header::AUTHORIZATION, bearer)
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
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
    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        "/api/sandboxes",
        serde_json::json!({ "name": name }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create sandbox: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("sandbox json");
    let id = Uuid::parse_str(v["id"].as_str().unwrap()).unwrap();
    let root = h
        .base_dir
        .join(v["root"].as_str().expect("root in response"));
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

fn tree_uri(sb: Uuid, dest: &str, path: Option<&str>) -> String {
    let base = format!("/api/sandboxes/{sb}/repos/{dest}/tree");
    match path {
        Some(p) => format!("{base}?path={}", urlencode(p)),
        None => base,
    }
}

fn file_uri(sb: Uuid, dest: &str, path: &str) -> String {
    format!(
        "/api/sandboxes/{sb}/repos/{dest}/file?path={}",
        urlencode(path)
    )
}

/// Minimal percent-encoding for the query values this test needs
/// (`/`, `.`, `..` — no shell metacharacters involved).
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[tokio::test]
async fn tree_sorts_dirs_first_then_files() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");
    let repo = root.join("git").join("app");
    std::fs::create_dir_all(repo.join("zz_dir")).unwrap();
    std::fs::create_dir_all(repo.join("aa_dir")).unwrap();
    std::fs::write(repo.join("z.txt"), "z").unwrap();
    std::fs::write(repo.join("a.txt"), "a").unwrap();

    let (status, body) = req(&h.app, Some(&h.bearer_a), &tree_uri(sb_id, "app", None)).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    let names: Vec<(&str, &str)> = entries
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["name"].as_str().unwrap()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("dir", "aa_dir"),
            ("dir", "zz_dir"),
            ("file", "a.txt"),
            ("file", "file.txt"),
            ("file", "z.txt"),
        ],
        "{v}"
    );
    assert_eq!(v["truncated"], false);
}

#[tokio::test]
async fn tree_refuses_dotdot_and_absolute() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");

    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("..")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "dotdot must be refused");
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("../../etc")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "dotdot chain must be refused"
    );
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("/etc")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "absolute must be refused");
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("~")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "tilde must be refused");
}

#[tokio::test]
async fn tree_refuses_symlinked_dirs() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let repo = root.join("git").join("app");
    make_repo(&root, "app");
    let outside = std::env::temp_dir().join(format!("nagent-explore-out-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("linkdir")).unwrap();

    let (status, body) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("linkdir")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "symlink dir must be refused: {body}"
    );
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &tree_uri(sb_id, "app", Some("linkdir/x")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "through symlink must be refused"
    );
    let _ = std::fs::remove_dir_all(&outside);
}

#[tokio::test]
async fn file_returns_text_content() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");
    std::fs::write(root.join("git/app/hello.txt"), "line1\nline2\n").unwrap();

    let uri = file_uri(sb_id, "app", "hello.txt");
    let (status, body) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["path"], "hello.txt");
    assert_eq!(v["content"], "line1\nline2\n");
    assert_eq!(v["total_lines"], 2);
    assert_eq!(v["truncated"], false);
    assert_eq!(v["size_bytes"], 12);
}

#[tokio::test]
async fn file_refuses_binary_and_directory() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");
    std::fs::write(root.join("git/app/image.png"), "x").unwrap();
    std::fs::create_dir_all(root.join("git/app/subdir")).unwrap();

    let uri = file_uri(sb_id, "app", "image.png");
    let (status, _) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "binary must be refused");
    let uri = file_uri(sb_id, "app", "subdir");
    let (status, _) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "directory must be refused");
    let uri = file_uri(sb_id, "app", "missing.txt");
    let (status, _) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "missing file must be refused"
    );
}

#[tokio::test]
async fn status_returns_porcelain_entries() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");
    std::fs::write(root.join("git/app/file.txt"), "one\ntwo\n").unwrap();
    std::fs::write(root.join("git/app/new.txt"), "n\n").unwrap();

    let uri = format!("/api/sandboxes/{sb_id}/repos/app/status");
    let (status, body) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    let file = data
        .iter()
        .find(|e| e["path"] == "file.txt")
        .expect("file.txt entry");
    assert_eq!(file["status"], " M", "unstaged modification: {v}");
    let new = data
        .iter()
        .find(|e| e["path"] == "new.txt")
        .expect("new.txt entry");
    assert_eq!(new["status"], "??", "untracked: {v}");
}

#[tokio::test]
async fn numstat_returns_added_deleted_counts() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    let sha1 = make_repo(&root, "app");
    std::fs::write(root.join("git/app/file.txt"), "one\ntwo\n").unwrap();
    std::fs::write(root.join("git/app/new.txt"), "a\nb\nc\n").unwrap();

    let uri = format!("/api/sandboxes/{sb_id}/repos/app/numstat?base={sha1}");
    let (status, body) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let files = v["files"].as_array().unwrap();
    let file = files
        .iter()
        .find(|f| f["path"] == "file.txt")
        .expect("file.txt numstat");
    assert_eq!(file["status"], "modified");
    assert_eq!(file["added"], 1);
    assert_eq!(file["deleted"], 0);
    let new = files
        .iter()
        .find(|f| f["path"] == "new.txt")
        .expect("new.txt numstat");
    assert_eq!(new["status"], "added");
    assert_eq!(new["added"], 3, "untracked lines counted: {v}");
    assert_eq!(v["stats"]["files"], 2);
    assert_eq!(v["stats"]["added"], 4);
    assert_eq!(v["stats"]["deleted"], 0);
    assert_eq!(v["truncated"], false);
}

#[tokio::test]
async fn explorer_cross_user_is_not_found() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "sb1").await;
    make_repo(&root, "app");

    let uris = [
        tree_uri(sb_id, "app", None),
        file_uri(sb_id, "app", "file.txt"),
        format!("/api/sandboxes/{sb_id}/repos/app/status"),
        format!("/api/sandboxes/{sb_id}/repos/app/numstat"),
    ];
    for uri in uris {
        let (status, _) = req(&h.app, Some(&h.bearer_b), &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "foreign user on {uri}");
    }
    let (status, _) = req(&h.app, None, &tree_uri(sb_id, "app", None)).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "anonymous must be refused"
    );
}

#[tokio::test]
async fn chat_worktree_explorer_endpoints_work() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt").await;
    let base_sha = make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let (status, body) = post_json(
        &h.app,
        &h.bearer_a,
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        serde_json::json!({ "session_id": session, "dest": "fixture" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create worktree: {body}");

    let cwt = |suffix: &str| format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}/{suffix}");

    // Tree: the worktree carries the clone's files.
    let (status, body) = req(&h.app, Some(&h.bearer_a), &cwt("tree")).await;
    assert_eq!(status, StatusCode::OK, "tree: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "file.txt"),
        "{v}"
    );

    // File: text content of the worktree copy.
    let (status, body) = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("{}?path=file.txt", cwt("file")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "file: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["content"], "one\n");

    // Modify inside the worktree, then status + numstat reflect it.
    let wt = root.join("worktrees").join(session.to_string());
    std::fs::write(wt.join("file.txt"), "one\ntwo\n").unwrap();
    std::fs::write(wt.join("extra.txt"), "e\n").unwrap();

    let (status, body) = req(&h.app, Some(&h.bearer_a), &cwt("status")).await;
    assert_eq!(status, StatusCode::OK, "status: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    assert!(
        data.iter()
            .any(|e| e["path"] == "file.txt" && e["status"] == " M"),
        "{v}"
    );
    assert!(
        data.iter()
            .any(|e| e["path"] == "extra.txt" && e["status"] == "??"),
        "{v}"
    );

    let (status, body) = req(&h.app, Some(&h.bearer_a), &cwt("numstat")).await;
    assert_eq!(status, StatusCode::OK, "numstat: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let files = v["files"].as_array().unwrap();
    let file = files
        .iter()
        .find(|f| f["path"] == "file.txt")
        .expect("file.txt numstat");
    assert_eq!(file["added"], 1);
    let extra = files
        .iter()
        .find(|f| f["path"] == "extra.txt")
        .expect("extra");
    assert_eq!(extra["status"], "added");
    assert_eq!(extra["added"], 1);
    // The default base is the creation commit recorded in the binding.
    assert_eq!(v["files"].as_array().unwrap().len(), 2, "{v}");
    let _ = base_sha;

    // Confinement on the chat-worktree surface too.
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("{}?path={}", cwt("tree"), urlencode("..")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "dotdot refused on chat worktree"
    );
    let (status, _) = req(
        &h.app,
        Some(&h.bearer_a),
        &format!("{}?path=image.png", cwt("file")),
    )
    .await;
    // image.png does not exist here — a missing file is also 400.
    assert_eq!(status, StatusCode::BAD_REQUEST, "missing file refused");
}

#[tokio::test]
async fn chat_worktree_foreign_session_is_not_found() {
    let h = boot().await;
    let (sb_id, root) = create_sandbox(&h, "cwt").await;
    make_repo(&root, "fixture");

    // A random session id (never bound, never given a worktree).
    let stranger = Uuid::new_v4();
    let uri = format!("/api/sandboxes/{sb_id}/chat-worktrees/{stranger}/tree");
    let (status, _) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "foreign session tree");

    // A session bound to user B must be invisible to user A.
    let b_session = bind_chat_session(&h, h.user_b, Some(sb_id)).await;
    let uri = format!("/api/sandboxes/{sb_id}/chat-worktrees/{b_session}/file?path=file.txt");
    let (status, _) = req(&h.app, Some(&h.bearer_a), &uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "cross-user session file");
}
