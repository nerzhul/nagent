//! End-to-end tests for the spec-first loop (plan 1797495944528, HL6):
//! the governed [`SpecWriteService`] (stage machine, section merge,
//! approved-section lock) over a REAL chat worktree, the HTTP surface
//! (`GET /api/specs`, `GET/DELETE /api/specs/:id`,
//! `GET /api/specs/:id/document`, `POST /api/specs/:id/decide`), the
//! human-gate transitions, the cross-user 404 posture and the
//! worktree-gone / session-gone 409s.
//!
//! The git fixtures are real local repos created with the git CLI
//! under the sandbox base dir (the `sandboxes_chat_worktree_e2e`
//! precedent): no network, no credential (AGENTS.md §6).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

use nagent_agents::agents::SpecSource;
use nagent_server::specs::source::SpecWriteService;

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
    state: Arc<nagent_server::AppState>,
    bearer_a: String,
    bearer_b: String,
    base_dir: PathBuf,
    store: nagent_db::Db,
    user_a: Uuid,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

async fn boot() -> Harness {
    let store = temp_store("specs_e2e").await;
    let user_a = store
        .admin()
        .users
        .create("a-specs@example.com", "A", "local", Some(b"hash"))
        .await
        .expect("create user A");
    let user_b = store
        .admin()
        .users
        .create("b-specs@example.com", "B", "local", Some(b"hash"))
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

    let base_dir = std::env::temp_dir().join(format!("nagent-specs-e2e-{}", Uuid::new_v4()));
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
                "sqlite://file:specs_e2e_app_{}?mode=memory&cache=shared",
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
    let app = nagent_server::http::build_router(state.clone()).layer(axum::Extension(
        axum::extract::ConnectInfo::<std::net::SocketAddr>(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            8080,
        ))),
    ));
    Harness {
        app,
        state,
        bearer_a,
        bearer_b,
        base_dir,
        store,
        user_a,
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

fn make_repo(root: &Path, dest: &str) {
    let repo = root.join("git").join(dest);
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "c1"]);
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
    let root = PathBuf::from(body["root"].as_str().expect("root in response"));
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

/// The full W1 stack: sandbox + fixture repo + bound chat session +
/// chat worktree. Returns `(sandbox_id, root, chat_session)`.
async fn stack(h: &Harness, tag: &str) -> (Uuid, PathBuf, Uuid) {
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
    assert_eq!(status, StatusCode::CREATED, "worktree: {body}");
    (sb_id, root, session)
}

fn service(h: &Harness) -> SpecWriteService {
    SpecWriteService::new(h.state.specs.clone().expect("specs state"))
}

fn doc_path(root: &Path, session: Uuid, spec_id: Uuid) -> PathBuf {
    root.join("worktrees")
        .join(session.to_string())
        .join(".nagent")
        .join("specs")
        .join(format!("{spec_id}.md"))
}

/// The whole human-gated loop over a real worktree: create → spec
/// gate → plan gate → tasks gate → `tasked`, with the stage machine
/// refusing every out-of-order write along the way.
#[tokio::test]
async fn spec_write_enforces_the_stage_machine_over_a_real_worktree() {
    let h = boot().await;
    let (_sb, root, session) = stack(&h, "specs-machine").await;
    let svc = service(&h);

    // Create: the spec section is the only one open at `spec_draft`.
    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "CSV export",
            Some("add CSV export to the budget tool"),
            "spec",
            "## goals\n- export rows",
            false,
        )
        .await
        .expect("first write");
    assert_eq!(env["ok"], true, "{env}");
    let spec_id = Uuid::parse_str(env["spec_id"].as_str().unwrap()).unwrap();
    assert_eq!(env["stage"], "spec_draft");
    assert_eq!(env["path"], format!(".nagent/specs/{spec_id}.md"));
    let doc = std::fs::read_to_string(doc_path(&root, session, spec_id)).expect("document");
    assert!(doc.starts_with("# CSV export\n"), "{doc}");
    assert!(doc.contains("## goals\n- export rows"), "{doc}");
    // The other sections exist but are empty.
    assert!(doc.contains("## Plan"), "{doc}");
    assert!(doc.contains("## Tasks"), "{doc}");

    // The plan section is NOT open at `spec_draft`.
    let err = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "plan",
            "x",
            false,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not open"), "{err:?}");

    // A revision of the open section is fine; with `request_review`
    // the gate opens and further writes are refused while awaiting.
    let env = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "spec",
            "## goals v2\n- export rows",
            true,
        )
        .await
        .expect("review request");
    assert_eq!(env["stage"], "spec_review");
    assert_eq!(env["review_opened"], true);
    let err = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "spec",
            "sneaky",
            false,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("awaiting a human decision"),
        "{err:?}"
    );

    // The human gate over HTTP: approve → plan_draft; approving again
    // is a 409 (nothing is awaiting).
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stage"], "plan_draft");
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Plan gate.
    let env = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "plan",
            "the plan",
            true,
        )
        .await
        .expect("plan write");
    assert_eq!(env["stage"], "plan_review");
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stage"], "tasks_draft");

    // Tasks gate → tasked.
    let env = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "tasks",
            "- [ ] task one",
            true,
        )
        .await
        .expect("tasks write");
    assert_eq!(env["stage"], "tasks_review");
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stage"], "tasked");

    // Everything is locked at `tasked` — including the spec section
    // whose gate passed first (the approved-section lock).
    let err = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "spec",
            "rewrite",
            false,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("locked"), "{err:?}");

    // The document carries every section, each at its approved content.
    let doc = std::fs::read_to_string(doc_path(&root, session, spec_id)).expect("document");
    assert!(doc.contains("## goals v2"), "{doc}");
    assert!(doc.contains("the plan"), "{doc}");
    assert!(doc.contains("- [ ] task one"), "{doc}");
    assert!(!doc.contains("sneaky"), "{doc}");
    assert!(!doc.contains("rewrite"), "{doc}");
}

/// A reject returns to the matching draft; the revision re-opens the
/// gate and the approve chain continues.
#[tokio::test]
async fn spec_reject_loops_back_to_draft_and_the_revision_reopens() {
    let h = boot().await;
    let (_sb, _root, session) = stack(&h, "specs-reject").await;
    let svc = service(&h);

    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "T",
            Some("ask"),
            "spec",
            "first draft",
            true,
        )
        .await
        .expect("write");
    let spec_id = Uuid::parse_str(env["spec_id"].as_str().unwrap()).unwrap();

    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "reject" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stage"], "spec_draft");

    // The section is writable again; the revision re-opens the gate.
    let env = svc
        .write(
            h.user_a,
            session,
            Some(spec_id),
            "",
            None,
            "spec",
            "second draft",
            true,
        )
        .await
        .expect("revision");
    assert_eq!(env["stage"], "spec_review");
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["stage"], "plan_draft");

    // An unknown decision value is a 400.
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "maybe" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// Every route is `for_user`-scoped: a foreign spec id is an
/// indistinguishable 404 everywhere.
#[tokio::test]
async fn specs_are_scoped_per_user() {
    let h = boot().await;
    let (_sb, _root, session) = stack(&h, "specs-scope").await;
    let svc = service(&h);
    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "Alice spec",
            Some("ask"),
            "spec",
            "body",
            false,
        )
        .await
        .expect("write");
    let spec_id = env["spec_id"].as_str().unwrap().to_string();

    // Bob's list is empty.
    let (status, body) = call_json(&h, "GET", "/api/specs", None, &h.bearer_b).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 0, "{body}");

    // Every id-addressed route 404s for Bob.
    for uri in [
        format!("/api/specs/{spec_id}"),
        format!("/api/specs/{spec_id}/document"),
    ] {
        let (status, _) = call(&h, "GET", &uri, None, &h.bearer_b).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}");
    }
    let (status, _) = call(
        &h,
        "POST",
        &format!("/api/specs/{spec_id}/decide"),
        Some(serde_json::json!({ "decision": "approve" })),
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_b,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Alice still sees and owns it.
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "Alice spec");
    assert_eq!(body["stage"], "spec_draft");
}

/// The document reads through the session's OWN worktree binding:
/// removing the worktree (or the session row) answers 409 while the
/// lifecycle row survives.
#[tokio::test]
async fn document_409s_when_the_worktree_or_session_is_gone() {
    let h = boot().await;
    let (sb_id, root, session) = stack(&h, "specs-doc").await;
    let svc = service(&h);
    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "Doc spec",
            Some("ask"),
            "spec",
            "the body",
            false,
        )
        .await
        .expect("write");
    let spec_id = env["spec_id"].as_str().unwrap().to_string();

    // The document reads back while the worktree exists.
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/specs/{spec_id}/document"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["content"].as_str().unwrap().contains("the body"));
    assert_eq!(body["truncated"], false);

    // Remove the worktree through the W1 route → 409, row survives.
    let (status, body) = call(
        &h,
        "DELETE",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees/{session}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/specs/{spec_id}/document"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Deleting the chat session row keeps the spec row (SET NULL) and
    // the document answers 409 "session was deleted". A second
    // session needs its OWN worktree first (one per session).
    let session2 = bind_chat_session(&h, h.user_a, Some(sb_id)).await;
    let (status, body) = call_json(
        &h,
        "POST",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        Some(serde_json::json!({ "session_id": session2, "dest": "fixture" })),
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "worktree 2: {body}");
    let env = svc
        .write(
            h.user_a,
            session2,
            None,
            "Doc spec 2",
            Some("ask"),
            "spec",
            "body 2",
            false,
        )
        .await
        .expect("write 2");
    let spec_id2 = Uuid::parse_str(env["spec_id"].as_str().unwrap()).unwrap();
    h.store
        .for_user(h.user_a)
        .chat_sessions()
        .delete(&session2.to_string())
        .await
        .expect("delete chat session");
    let (status, body) = call(
        &h,
        "GET",
        &format!("/api/specs/{spec_id2}/document"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("chat session was deleted"), "{body}");
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/specs/{spec_id2}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["session_id"].is_null(), "{body}");
    let _ = root;
}

/// DELETE drops the lifecycle row; the worktree document (repo
/// content) is untouched.
#[tokio::test]
async fn delete_drops_the_row_and_keeps_the_worktree_file() {
    let h = boot().await;
    let (_sb, root, session) = stack(&h, "specs-delete").await;
    let svc = service(&h);
    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "Doomed",
            Some("ask"),
            "spec",
            "body",
            false,
        )
        .await
        .expect("write");
    let spec_id = Uuid::parse_str(env["spec_id"].as_str().unwrap()).unwrap();

    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        doc_path(&root, session, spec_id).exists(),
        "the worktree document is repo content — deleting the row must not touch it"
    );
    // Deleting twice 404s.
    let (status, _) = call(
        &h,
        "DELETE",
        &format!("/api/specs/{spec_id}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `spec_write` bootstraps the session's worktree on the first write
/// when the sandbox holds a repo clone — Plan mode cannot run the
/// Act-mode `local_git_worktree` tool, so without the auto-create the
/// loop deadlocked for every session that never had a worktree.
#[tokio::test]
async fn spec_write_bootstraps_the_missing_worktree() {
    let h = boot().await;
    // Sandbox + repo clone, but NO chat worktree for the session.
    let (sb_id, root) = create_sandbox(&h, "auto-wt").await;
    make_repo(&root, "fixture");
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;

    let svc = service(&h);
    let env = svc
        .write(
            h.user_a,
            session,
            None,
            "Auto worktree",
            Some("ask"),
            "spec",
            "the body",
            false,
        )
        .await
        .expect("write");
    let spec_id = Uuid::parse_str(env["spec_id"].as_str().unwrap()).unwrap();

    // The document exists inside the auto-created worktree…
    let doc = std::fs::read_to_string(doc_path(&root, session, spec_id)).expect("document");
    assert!(doc.contains("the body"), "{doc}");
    // …and the binding is recorded (the W1 route lists it).
    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/sandboxes/{sb_id}/chat-worktrees"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = body["data"].as_array().expect("array");
    assert!(
        list.iter().any(
            |w| w["session_id"] == serde_json::json!(session.to_string())
                && w["dest"] == serde_json::json!("fixture")
        ),
        "the auto-created worktree must be listed: {body}"
    );
}

/// Every prerequisite failure names its own remediation (the bare
/// `chat session not found` collapsed them all).
#[tokio::test]
async fn spec_write_names_the_missing_prerequisite() {
    let h = boot().await;
    let svc = service(&h);

    // No sandbox attached.
    let session = bind_chat_session(&h, h.user_a, None).await;
    let err = svc
        .write(
            h.user_a,
            session,
            None,
            "T",
            Some("ask"),
            "spec",
            "b",
            false,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("no dev sandbox attached"),
        "{err:?}"
    );

    // Sandbox without a repo clone.
    let (sb_id, _root) = create_sandbox(&h, "empty-wt").await;
    let session = bind_chat_session(&h, h.user_a, Some(sb_id)).await;
    let err = svc
        .write(
            h.user_a,
            session,
            None,
            "T",
            Some("ask"),
            "spec",
            "b",
            false,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no repo clone"), "{err:?}");
}

/// The list endpoint: newest activity first, `?session_id=` filter,
/// and the row JSON carries the lifecycle fields.
#[tokio::test]
async fn list_carries_the_rows_and_the_session_filter() {
    let h = boot().await;
    let (_sb, _root, session) = stack(&h, "specs-list").await;
    let svc = service(&h);
    for title in ["one", "two"] {
        svc.write(
            h.user_a,
            session,
            None,
            title,
            Some("ask"),
            "spec",
            "body",
            false,
        )
        .await
        .expect("write");
    }
    let (status, body) = call_json(&h, "GET", "/api/specs", None, &h.bearer_a).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2, "{body}");
    let titles: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["title"].as_str().unwrap())
        .collect();
    // Both rows are present. Second-granularity `updated_at` makes
    // the exact order of same-second writes ambiguous — assert the
    // set, not the order.
    let mut sorted = titles.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec!["one", "two"], "{body}");

    let (status, body) = call_json(
        &h,
        "GET",
        &format!("/api/specs?session_id={session}"),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2, "{body}");

    let (status, _) = call(
        &h,
        "GET",
        &format!("/api/specs?session_id={}", Uuid::new_v4()),
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(
        &h,
        "GET",
        "/api/specs?session_id=not-a-uuid",
        None,
        &h.bearer_a,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}
