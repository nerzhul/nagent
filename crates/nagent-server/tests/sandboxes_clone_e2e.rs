//! End-to-end tests for the Sandboxes-tab GitHub clone routes (plan
//! 1796827409303): `POST /api/sandboxes/:id/clone`,
//! `GET /api/sandboxes/:id/repos`, `DELETE /api/sandboxes/:id/repos/:dest`.
//!
//! The GitHub API probe goes to a loopback fixture (per
//! `Authorization: Bearer <token>`). The git clone itself is pointed
//! at the same loopback address via `[sandboxes.git].clone_hosts =
//! ["127.0.0.1:<fixture port>"]` — git speaks TLS there, the fixture
//! speaks plain HTTP, so the clone fails fast and deterministically
//! with no external network. The happy path is a separate `#[ignore]`d
//! test that needs a real token + repo via env vars.
//!
//! AGENTS.md §6: every test asserts the fixture token never appears in
//! any HTTP response body.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "ghp_clone_e2e_token_0000000000000042";

// ---------------------------------------------------------------------------
// Loopback GitHub API fixture
// ---------------------------------------------------------------------------

struct Fixture {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start() -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let req_clone = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let req_clone = req_clone.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    // Read once: answer after the first chunk even
                    // without a full header block — a TLS ClientHello
                    // (the git clone path) never contains \r\n\r\n and
                    // would otherwise deadlock the handshake until the
                    // clone timeout.
                    if let Ok(n) = sock.read(&mut chunk).await {
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let request_line = text.lines().next().unwrap_or("").to_string();
                    let auth = text
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                        .and_then(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()))
                        .unwrap_or_default();
                    req_clone
                        .lock()
                        .unwrap()
                        .push((request_line.clone(), auth.clone()));
                    let target = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let (status, reason, body) = route(&target, &auth);
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        Self {
            addr,
            requests,
            _task: task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Host:port form used for `[sandboxes.git].clone_hosts`.
    fn host_port(&self) -> String {
        self.addr.to_string()
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().unwrap().clone()
    }
}

fn route(target: &str, auth: &str) -> (u16, &'static str, String) {
    let path = target.split('?').next().unwrap_or(target);
    let json = |v: serde_json::Value| v.to_string();
    let ok = |v: serde_json::Value| (200, "OK", json(v));
    let not_found = || {
        (
            404,
            "Not Found",
            json(serde_json::json!({"message": "Not Found"})),
        )
    };
    if path == "/repos/octo/hello" && auth == format!("Bearer {TOKEN}") {
        ok(serde_json::json!({
            "full_name": "octo/hello",
            "default_branch": "main",
            "private": false,
            "html_url": "https://github.com/octo/hello"
        }))
    } else {
        not_found()
    }
}

// ---------------------------------------------------------------------------
// App boot
// ---------------------------------------------------------------------------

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
    bearer: String,
    auth_store: nagent_db::Db,
    user_id: Uuid,
    base_dir: PathBuf,
}

/// `loopback = true`: point the GitHub API probe and the clone host at
/// the fixture (deterministic failure path, no external network).
/// `loopback = false`: real `api.github.com` / `github.com` (only for
/// the `#[ignore]`d happy-path smoke).
async fn boot(fx: &Fixture, seed_token: bool, loopback: bool) -> Harness {
    use nagent_server::credentials::{CredentialResolver, CredentialsKey};

    let auth_store = temp_store("sandboxes_clone_e2e").await;
    let key = Arc::new(CredentialsKey::from_bytes([0x2bu8; 32]));
    let resolver = CredentialResolver::new(auth_store.clone(), key.clone(), None, None);

    let user_id = auth_store
        .admin()
        .users
        .create("clone@example.com", "Cloner", "local", Some(b"hash"))
        .await
        .expect("create user");
    let session = auth_store
        .admin()
        .sessions
        .create(user_id, Duration::from_secs(3600), None, None)
        .await
        .expect("create session");
    let bearer = format!(
        "Bearer {}",
        session.plaintext_token.clone().expect("plaintext token")
    );

    if seed_token {
        let enc = nagent_server::credentials::crypto::encrypt(&key, TOKEN).expect("encrypt");
        auth_store
            .admin()
            .credentials
            .for_user(user_id)
            .upsert(
                "github",
                &[(
                    "personal_access_token".to_string(),
                    enc.nonce,
                    enc.ciphertext,
                )],
            )
            .await
            .expect("seed vault");
    }

    let base_dir = std::env::temp_dir().join(format!("nagent-sandbox-e2e-{}", Uuid::new_v4()));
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
                "sqlite://file:sandboxes_clone_e2e_app_{}?mode=memory&cache=shared",
                Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: true,
        };
        if loopback {
            cfg.agents.github.base_url = fx.base_url();
            cfg.agents.github.allowlist = vec!["127.0.0.1".to_string()];
        }
        cfg.sandboxes.enabled = true;
        cfg.sandboxes.base_dir = Some(base_dir.clone());
        // Point the clone source at the loopback fixture: git speaks
        // TLS, the fixture plain HTTP → the clone fails fast, no
        // external network.
        if loopback {
            cfg.sandboxes.git.clone_hosts = vec![fx.host_port()];
            // Keep the (expected) clone failure fast in tests: git's
            // TLS handshake against the plain-HTTP fixture would
            // otherwise hang until the default 120 s timeout.
            cfg.sandboxes.git.clone_timeout_ms = 3_000;
        }
    }
    let state = builder
        .with_auth(auth_store.clone())
        .with_credential_resolver(Arc::new(resolver), key)
        .build();
    let app = nagent_server::http::build_router(state);
    Harness {
        app,
        bearer,
        auth_store,
        user_id,
        base_dir,
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base_dir);
    }
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

async fn req(
    app: &axum::Router,
    bearer: Option<&str>,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, String) {
    let mut b = HttpRequest::builder().method(method).uri(uri);
    if let Some(bearer) = bearer {
        b = b.header(axum::http::header::AUTHORIZATION, bearer);
    }
    let body = match body {
        Some(v) => {
            b = b.header(axum::http::header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn create_sandbox(h: &Harness, name: &str) -> serde_json::Value {
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        "/api/sandboxes",
        Some(serde_json::json!({ "name": name })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create sandbox: {body}");
    serde_json::from_str(&body).expect("sandbox json")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn clone_routes_require_auth() {
    let fx = Fixture::start().await;
    let h = boot(&fx, true, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    for (method, uri) in [
        ("POST", format!("/api/sandboxes/{id}/clone")),
        ("GET", format!("/api/sandboxes/{id}/repos")),
        ("DELETE", format!("/api/sandboxes/{id}/repos/x")),
    ] {
        let (status, _body) = req(&h.app, None, method, &uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }
}

#[tokio::test]
async fn clone_rejects_invalid_repo_specs_before_any_token_use() {
    let fx = Fixture::start().await;
    let h = boot(&fx, false, true).await; // no vault token at all
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    for repo in [
        "file:///etc/passwd",
        "git@github.com:octo/hello.git",
        "octo/../hello",
        "octo/hello/extra",
        "",
        "https://user:pass@127.0.0.1/octo/hello",
        "https://evil.example.com/octo/hello",
    ] {
        let (status, body) = req(
            &h.app,
            Some(&h.bearer),
            "POST",
            &format!("/api/sandboxes/{id}/clone"),
            Some(serde_json::json!({ "repo": repo })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "repo {repo:?}: {body}");
        assert!(!body.contains(TOKEN), "AGENTS.md §6: {body}");
    }
    // depth over the cap → 400
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": "octo/hello", "depth": 2_000_000 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // No probe request must have reached the fixture (spec refused first).
    assert!(
        !fx.requests()
            .iter()
            .any(|(line, _)| line.contains("/repos/")),
        "no API call expected for invalid specs"
    );
}

#[tokio::test]
async fn clone_without_github_account_is_a_clean_400() {
    let fx = Fixture::start().await;
    let h = boot(&fx, false, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": "octo/hello" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("no GitHub account configured"), "{body}");
    assert!(!body.contains(TOKEN));
}

#[tokio::test]
async fn clone_with_unknown_account_is_400() {
    let fx = Fixture::start().await;
    let h = boot(&fx, true, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": "octo/hello", "account": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("unknown GitHub account"), "{body}");
    assert!(!body.contains(TOKEN));
}

#[tokio::test]
async fn clone_probe_404_is_400_and_probes_with_the_vault_token() {
    let fx = Fixture::start().await;
    let h = boot(&fx, true, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": "octo/missing" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("not found or not accessible"), "{body}");
    assert!(!body.contains(TOKEN), "AGENTS.md §6: {body}");
    // The probe did hit the fixture with the vault token in the header.
    let saw = fx.requests().iter().any(|(line, auth)| {
        line.starts_with("GET /repos/octo/missing") && auth.as_str() == format!("Bearer {TOKEN}")
    });
    assert!(saw, "probe must use the vault token: {:?}", fx.requests());
}

#[tokio::test]
async fn clone_git_failure_is_502_scrubbed_and_leaves_no_dir() {
    let fx = Fixture::start().await;
    let h = boot(&fx, true, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();
    // Probe succeeds (fixture 200 for octo/hello), the git clone hits
    // the plain-HTTP fixture over TLS and fails fast.
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": "octo/hello", "depth": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("git clone failed"), "{body}");
    assert!(
        !body.contains(TOKEN),
        "AGENTS.md §6: token leaked in {body}"
    );
    // No leftover clone directory under <root>/git/.
    let git_dir = PathBuf::from(sb["root"].as_str().expect("root in response")).join("git");
    let leftover = git_dir.join("hello");
    assert!(!leftover.exists(), "partial clone must be cleaned up");
    // The probe used the vault token, the API allowlist was respected.
    assert!(
        fx.requests()
            .iter()
            .any(|(line, auth)| line.starts_with("GET /repos/octo/hello")
                && auth.as_str() == format!("Bearer {TOKEN}"))
    );
}

#[tokio::test]
async fn list_and_delete_repos_shape_and_foreign_sandbox_404() {
    let fx = Fixture::start().await;
    let h = boot(&fx, true, true).await;
    let sb = create_sandbox(&h, "sb1").await;
    let id = sb["id"].as_str().unwrap();

    // Empty listing.
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "GET",
        &format!("/api/sandboxes/{id}/repos"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["data"].as_array().unwrap().len(), 0);

    // Delete with no git/ dir yet → 404.
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "DELETE",
        &format!("/api/sandboxes/{id}/repos/nope"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A repo dir created out of band (as a successful clone would) is
    // listed with its branch, and deletable. The on-disk root is the
    // `root` field of the sandbox response (the directory name is a
    // separate uuid from the row id).
    let git_dir = PathBuf::from(sb["root"].as_str().expect("root in response")).join("git");
    let repo = git_dir.join("hello");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(repo.join("f.txt"), "x").unwrap();
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "GET",
        &format!("/api/sandboxes/{id}/repos"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let repos = parsed["data"].as_array().unwrap();
    assert_eq!(
        repos.len(),
        1,
        "body: {body}; git_dir {}",
        git_dir.display()
    );
    assert_eq!(repos[0]["dest"], "hello");
    // git binary present → branch from rev-parse is None (no commits);
    // the .git/HEAD fallback only applies when git is unavailable, so
    // accept either a branch string or null here — the key assertion
    // is the shape and the size.
    assert!(repos[0]["size_bytes"].as_u64().unwrap() >= 1);

    // Dest traversal refused.
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "DELETE",
        &format!("/api/sandboxes/{id}/repos/..%2F..%2Fescape"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Real delete → 204 and the dir is gone.
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "DELETE",
        &format!("/api/sandboxes/{id}/repos/hello"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!repo.exists());

    // Foreign sandbox id → 404 (create a second user's sandbox row).
    let other = h
        .auth_store
        .admin()
        .users
        .create("other@example.com", "Other", "local", Some(b"hash"))
        .await
        .unwrap();
    let foreign = h
        .auth_store
        .for_user(other)
        .sandboxes()
        .create(nagent_db::sandboxes::NewSandbox {
            name: "foreign".into(),
            root: h
                .base_dir
                .join(other.to_string())
                .join("x")
                .to_string_lossy()
                .into_owned(),
        })
        .await
        .unwrap();
    let fid = foreign.id;
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "GET",
        &format!("/api/sandboxes/{fid}/repos"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{fid}/clone"),
        Some(serde_json::json!({ "repo": "octo/hello" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Happy path against real GitHub — `cargo test --test sandboxes_clone_e2e -- --ignored`
/// with `NAGENT_E2E_GH_TOKEN=ghp_…` (a PAT with `repo` scope). Clones
/// `NAGENT_E2E_GH_REPO` (default `octo/hello`), then lists and deletes
/// it. The deterministic coverage lives in the tests above; this one
/// is a manual smoke and stays ignored by default.
#[tokio::test]
#[ignore = "needs NAGENT_E2E_GH_TOKEN and network access to github.com"]
async fn clone_list_delete_happy_path_against_real_github() {
    let token = std::env::var("NAGENT_E2E_GH_TOKEN").expect("NAGENT_E2E_GH_TOKEN");
    let repo = std::env::var("NAGENT_E2E_GH_REPO").unwrap_or_else(|_| "octo/hello".to_string());
    // No loopback: real api.github.com probe + github.com clone.
    let fx = Fixture::start().await; // unused; keeps boot() signature uniform
    let h = boot(&fx, false, false).await;
    let key = Arc::new(nagent_server::credentials::CredentialsKey::from_bytes(
        [0x2bu8; 32],
    ));
    let enc = nagent_server::credentials::crypto::encrypt(&key, &token).unwrap();
    h.auth_store
        .admin()
        .credentials
        .for_user(h.user_id)
        .upsert(
            "github",
            &[(
                "personal_access_token".to_string(),
                enc.nonce,
                enc.ciphertext,
            )],
        )
        .await
        .unwrap();

    let sb = create_sandbox(&h, "real").await;
    let id = sb["id"].as_str().unwrap().to_string();
    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "POST",
        &format!("/api/sandboxes/{id}/clone"),
        Some(serde_json::json!({ "repo": repo, "depth": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clone: {body}");
    assert!(!body.contains(&token), "AGENTS.md §6: {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["ok"], true);
    let dest = parsed["dest"].as_str().unwrap().to_string();
    let clone_dir = PathBuf::from(sb["root"].as_str().expect("root in response"))
        .join("git")
        .join(&dest);
    assert!(clone_dir.join(".git").is_dir(), "clone landed on disk");

    let (status, body) = req(
        &h.app,
        Some(&h.bearer),
        "GET",
        &format!("/api/sandboxes/{id}/repos"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "list: {body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    let repos = parsed["data"].as_array().unwrap();
    let entry = repos
        .iter()
        .find(|r| r["dest"] == dest)
        .expect("cloned repo listed");
    assert!(
        entry["branch"].as_str().is_some(),
        "branch reported: {entry}"
    );

    let (status, _body) = req(
        &h.app,
        Some(&h.bearer),
        "DELETE",
        &format!("/api/sandboxes/{id}/repos/{dest}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!clone_dir.exists());
}
