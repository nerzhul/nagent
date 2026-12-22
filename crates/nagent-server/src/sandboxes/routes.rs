//! HTTP routes for the sandboxes subsystem:
//!
//! - `GET    /api/sandboxes`                — list the caller's sandboxes (+ size)
//! - `POST   /api/sandboxes {name}`          — create (201)
//! - `GET    /api/sandboxes/{id}`             — one sandbox (+ size)
//! - `PATCH  /api/sandboxes/{id} {name?}`     — rename
//! - `DELETE /api/sandboxes/{id}`             — hard delete (confined)
//! - `GET/POST/DELETE /api/sandboxes/{id}/chat-worktrees[/{session_id}]`
//!   — chat-session worktree lifecycle
//! - `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/diff` —
//!   read-only diff of a chat-session worktree against its creation
//!   commit (JSON hunks or `application/x-patch`)
//! - `GET /api/sandboxes/{id}/repos/{dest}/{tree,file,status,numstat}`
//!   — read-only worktree explorer surface (plan 1797927782729); the
//!   same four endpoints exist under
//!   `/api/sandboxes/{id}/chat-worktrees/{session_id}/`
//! - `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/sync` —
//!   fetch + rebase a chat-session worktree onto the fresh upstream;
//!   a conflict leaves the rebase stopped for the chat session to fix
//! - `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/commit` —
//!   stage named files + create a local commit authored by the caller;
//!   never pushed (AGENTS.md §7)
//! - `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish` —
//!   the deterministic publish pipeline (squash → rebase onto the
//!   upstream default branch → push → draft PR); parks on a rebase
//!   conflict for the chat session to fix
//! - `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish/resume` —
//!   continue a parked publish once the chat resolved the conflicts
//! - `GET    /v1/chat/session/{sid}`          — `{id, sandbox_id}` of the session
//! - `PATCH  /v1/chat/session/{sid} {sandbox}` — attach/detach a sandbox to the session
//!
//! All routes sit in the auth-protected subtree (mounted only inside
//! the `auth.enabled` block, like blueprints), so `RequireAuth` +
//! CSRF apply; every handler additionally re-checks CSRF on writes.
//! Every DB access is scoped by the caller's `user_id` — a foreign id
//! is 404, never distinguishable.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::middleware::check_csrf;
use crate::auth::session::AuthUser;
use axum::Extension as AxumExtension;

use super::{
    SandboxError, SandboxesState, clone, create_sandbox, delete_sandbox, resolve_for_chat,
    resolve_sandbox, sandbox_size, user_total_bytes, worktree,
};

fn sandboxes_state(state: &Arc<AppState>) -> Result<&SandboxesState, AuthError> {
    state.sandboxes.as_ref().ok_or_else(|| {
        AuthError::Internal("sandboxes subsystem disabled (SANDBOXES_ENABLED=false)".into())
    })
}

fn auth_store(state: &Arc<AppState>) -> Result<nagent_db::Db, AuthError> {
    Ok(state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal(
            "/api/sandboxes mounted without an auth backend".into(),
        ))?
        .store
        .clone())
}

fn record_audit(store: &nagent_db::Db, user_id: Uuid, kind: &str) {
    store.admin().events.record(nagent_db::NewAuthEvent {
        user_id: Some(user_id),
        kind: kind.to_string(),
        provider: "sandboxes".to_string(),
        target_service: None,
        ip: None,
        user_agent: None,
    });
}

/// Count the top-level directories under `<root>/<sub>` — the number
/// of worktrees currently living there (chat sessions / runs). Any
/// error (missing dir, unreadable root) counts as zero: the widget
/// and the tab both degrade to "nothing here" rather than failing.
fn count_worktree_dirs(root: &std::path::Path, sub: &str) -> u64 {
    let Ok(rd) = std::fs::read_dir(root.join(sub)) else {
        return 0;
    };
    let mut n = 0u64;
    for entry in rd.flatten() {
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            n += 1;
        }
    }
    n
}

fn to_json(state: &SandboxesState, row: &nagent_db::sandboxes::SandboxRow) -> Value {
    // UI hygiene: never emit the absolute root — it would leak the
    // server-side base_dir layout into API responses and devtools.
    // The relative form (`<user_id>/<sandbox_id>`) still identifies
    // the directory for API consumers.
    let root = std::path::Path::new(&row.root)
        .strip_prefix(&state.base_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    json!({
        "id": row.id,
        "name": row.name,
        "root": root,
        "size_bytes": sandbox_size(state, &row.root),
        "chat_worktrees": count_worktree_dirs(std::path::Path::new(&row.root), worktree::CHAT_WORKTREES_DIR_NAME),
        "run_worktrees": count_worktree_dirs(std::path::Path::new(&row.root), worktree::RUNS_DIR_NAME),
        "rules_opt_out": row.rules_opt_out,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

fn map_err(e: SandboxError) -> AuthError {
    match e {
        SandboxError::InvalidName(m) => AuthError::BadRequest(m),
        SandboxError::NotFound | SandboxError::RootUnavailable => AuthError::NotFound,
        SandboxError::Escape => AuthError::Internal("sandbox root escaped base_dir".into()),
        SandboxError::Conflict(m) => AuthError::Conflict(m),
        SandboxError::Io(m) => AuthError::Internal(m),
        SandboxError::Db(e) => AuthError::Internal(e.to_string()),
    }
}

pub async fn list_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let rows = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?
        .store
        .for_user(user.id)
        .sandboxes()
        .list()
        .await
        .map_err(AuthError::from)?;
    let data: Vec<Value> = rows.iter().map(|r| to_json(sb, r)).collect();
    Ok(Json(json!({ "data": data, "count": rows.len() })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CreateSandboxBody {
    pub name: String,
}

pub async fn create_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Json(body): Json<CreateSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let row = create_sandbox(sb, user.id, &body.name)
        .await
        .map_err(map_err)?;
    record_audit(&store, user.id, "sandbox_create_ok");
    Ok((StatusCode::CREATED, Json(to_json(sb, &row))).into_response())
}

#[derive(Debug, Deserialize)]
pub struct IdPath {
    pub id: String,
}

fn parse_id(p: &IdPath) -> Result<Uuid, AuthError> {
    parse_uuid(&p.id)
}

fn parse_uuid(raw: &str) -> Result<Uuid, AuthError> {
    Uuid::parse_str(raw).map_err(|_| AuthError::BadRequest("invalid sandbox id".into()))
}

pub async fn get_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let row = state
        .auth
        .as_ref()
        .ok_or(AuthError::Internal("no auth backend".into()))?
        .store
        .for_user(user.id)
        .sandboxes()
        .get(id)
        .await
        .map_err(AuthError::from)?
        .ok_or(AuthError::NotFound)?;
    Ok(Json(to_json(sb, &row)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct PatchSandboxBody {
    #[serde(default)]
    pub name: Option<String>,
    /// Per-sandbox opt-out for the project-rules injection (plan
    /// 1797985400000 H5).
    #[serde(default)]
    pub rules_opt_out: Option<bool>,
}

pub async fn rename_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
    Json(body): Json<PatchSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    if body.name.is_none() && body.rules_opt_out.is_none() {
        return Err(AuthError::BadRequest("nothing to update".into()));
    }
    let mut row = match body.name.as_deref() {
        Some(name) => store
            .for_user(user.id)
            .sandboxes()
            .rename(id, name)
            .await
            .map_err(|e| match e {
                nagent_db::Error::Conflict(m) => AuthError::Conflict(m),
                other => AuthError::from(other),
            })?
            .ok_or(AuthError::NotFound)?,
        None => store
            .for_user(user.id)
            .sandboxes()
            .get(id)
            .await
            .map_err(AuthError::from)?
            .ok_or(AuthError::NotFound)?,
    };
    if let Some(opt_out) = body.rules_opt_out {
        row = store
            .for_user(user.id)
            .sandboxes()
            .set_rules_opt_out(id, opt_out)
            .await
            .map_err(AuthError::from)?
            .unwrap_or(row);
    }
    let _ = sb;
    record_audit(&store, user.id, "sandbox_update_ok");
    Ok(Json(to_json(sb, &row)).into_response())
}

pub async fn delete_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    delete_sandbox(sb, user.id, id).await.map_err(map_err)?;
    record_audit(&store, user.id, "sandbox_delete_ok");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize)]
pub struct SidPath {
    pub sid: String,
}

#[derive(Debug, Serialize)]
pub struct SessionSandboxInfo {
    pub id: String,
    pub sandbox_id: Option<Uuid>,
}

/// `GET /v1/chat/session/{sid}` — the session's id + attached sandbox
/// (404 when the session is not bound to the caller).
pub async fn get_session_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<SidPath>,
) -> Result<Response, AuthError> {
    let _ = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let sessions = store.for_user(user.id).chat_sessions();
    let sandbox_id = sessions
        .get_sandbox(&path.sid)
        .await
        .map_err(|_| AuthError::NotFound)?;
    Ok(Json(SessionSandboxInfo {
        id: path.sid.clone(),
        sandbox_id,
    })
    .into_response())
}

#[derive(Debug, Deserialize)]
pub struct SetSessionSandboxBody {
    /// Sandbox id to attach; `null` detaches.
    pub sandbox: Option<String>,
}

/// `PATCH /v1/chat/session/{sid} {sandbox}` — attach/detach a sandbox.
/// The id is validated for ownership: a foreign/unknown id → 400.
pub async fn set_session_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<SidPath>,
    Json(body): Json<SetSessionSandboxBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let _ = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let sandbox_id = match body
        .sandbox
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let id = Uuid::parse_str(raw)
                .map_err(|_| AuthError::BadRequest("invalid sandbox id".into()))?;
            // Ownership check: resolve through the scoped repo — a
            // foreign id is invisible here.
            let owned = store
                .for_user(user.id)
                .sandboxes()
                .resolve(id)
                .await
                .map_err(AuthError::from)?;
            if owned.is_none() {
                return Err(AuthError::BadRequest(
                    "unknown sandbox id for this user".into(),
                ));
            }
            Some(id)
        }
        None => None,
    };
    store
        .for_user(user.id)
        .chat_sessions()
        .set_sandbox(&path.sid, sandbox_id)
        .await
        .map_err(|_| AuthError::NotFound)?;
    Ok(Json(json!({ "id": path.sid, "sandbox_id": sandbox_id })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CloneBody {
    /// `owner/name` or an `https://<allowed-host>/owner/name[.git]` URL.
    pub repo: String,
    /// GitHub account name (`"default"` = the PAT field, a named entry
    /// of the `github.accounts` blob); absent → `default_account` →
    /// `"default"`.
    pub account: Option<String>,
    pub branch: Option<String>,
    /// `--depth`; 0 means full clone. UI default 1.
    pub depth: Option<u32>,
    /// Local directory under `<sandbox_root>/git/`; default = repo name.
    pub dest: Option<String>,
}

/// Tail of a captured stream for the error response (last 2 KiB,
/// char-boundary safe). Already scrubbed of the token by the caller.
fn tail2k(s: &str) -> String {
    if s.len() <= 2048 {
        s.to_string()
    } else {
        s.chars()
            .rev()
            .take(2048)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    }
}

/// Clone a GitHub repo into `<sandbox_root>/git/<dest>` with the
/// caller's saved GitHub account. The token is resolved server-side
/// and injected through a temp `GIT_ASKPASS` — never in argv, env,
/// logs, audit rows or the response (AGENTS.md §6). Synchronous in v1
/// (bounded by `[sandboxes.git].clone_timeout_ms`).
pub async fn clone_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
    Json(body): Json<CloneBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    let spec = clone::parse_repo_spec(&body.repo, &sb.cfg.git.clone_hosts)
        .map_err(AuthError::BadRequest)?;
    let dest = body
        .dest
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&spec.default_dest())
        .to_string();
    if let Some(b) = body.branch.as_deref() {
        clone::validate_branch(b).map_err(AuthError::BadRequest)?;
    }
    if let Some(d) = body.depth
        && d > clone::MAX_CLONE_DEPTH
    {
        return Err(AuthError::BadRequest(format!(
            "`depth` must be <= {}",
            clone::MAX_CLONE_DEPTH
        )));
    }
    let (account_name, token) =
        match clone::resolve_github_token(sb, user.id, body.account.as_deref()).await {
            Ok(v) => v,
            Err(clone::TokenError::NotConfigured) => {
                return Err(AuthError::BadRequest(
                    "no GitHub account configured — add one in Settings → Integrations (github)"
                        .into(),
                ));
            }
            Err(clone::TokenError::UnknownAccount(n)) => {
                return Err(AuthError::BadRequest(format!(
                    "unknown GitHub account `{n}`"
                )));
            }
            Err(clone::TokenError::Vault(m)) => {
                return Err(AuthError::BadRequest(format!(
                    "the saved github.accounts blob is invalid: {m}"
                )));
            }
        };
    // Probe access + default branch through the API (egress allowlist
    // applies inside `GithubClient::get`; the token stays in the header).
    let repo_json = match sb
        .github
        .get(&token, &format!("/repos/{}/{}", spec.owner, spec.repo), &[])
        .await
    {
        Ok(v) => v,
        Err(nagent_github::GithubError::Upstream { status: 404, .. }) => {
            record_audit(&store, user.id, "sandbox_clone_failed");
            return Err(AuthError::BadRequest(format!(
                "repo {}/{} not found or not accessible with account `{account_name}`",
                spec.owner, spec.repo
            )));
        }
        Err(nagent_github::GithubError::Unauthorized(_)) => {
            record_audit(&store, user.id, "sandbox_clone_failed");
            return Err(AuthError::BadRequest(format!(
                "GitHub rejected the token of account `{account_name}` (401) — re-add the account"
            )));
        }
        Err(e) => {
            record_audit(&store, user.id, "sandbox_clone_failed");
            return Err(AuthError::BadGateway(e.to_string()));
        }
    };
    let default_branch = repo_json
        .get("default_branch")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let branch = match &body.branch {
        Some(b) => Some(b.trim().to_string()),
        None => default_branch,
    };

    // Confine the clone under <root>/git/.
    let root = resolved.root;
    let git_dir = root.join(clone::GIT_DIR_NAME);
    tokio::fs::create_dir_all(&git_dir)
        .await
        .map_err(|e| AuthError::Internal(format!("cannot create git/ dir: {e}")))?;
    let git_canon = tokio::fs::canonicalize(&git_dir)
        .await
        .map_err(|e| AuthError::Internal(format!("cannot canonicalise git/ dir: {e}")))?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    let target = clone::resolve_dest(&git_canon, &dest).map_err(AuthError::BadRequest)?;
    clone::ensure_dest_available(&target).map_err(AuthError::BadRequest)?;

    // Quota pre-check: refuse when already at the cap.
    let used = user_total_bytes(sb, user.id).await.map_err(map_err)?;
    if used >= sb.cfg.max_total_bytes_per_user {
        return Err(AuthError::Conflict(format!(
            "sandbox quota exceeded: {used} of {} bytes already used across your sandboxes",
            sb.cfg.max_total_bytes_per_user
        )));
    }

    let guard = clone::AskpassGuard::new(&token).map_err(map_err)?;
    let url = spec.clone_url();
    let outcome = clone::run_git_clone(&clone::CloneParams {
        git_dir: &git_canon,
        url: &url,
        dest: &dest,
        branch: branch.as_deref(),
        depth: body.depth,
        guard: &guard,
        timeout_ms: sb.cfg.git.clone_timeout_ms,
        max_output_bytes: sb.cfg.git.max_clone_output_bytes,
        token: &token,
    })
    .await
    .map_err(map_err)?;

    if outcome.exit_code == Some(0) {
        // Quota post-check: over the cap → remove the clone, fail.
        let total = user_total_bytes(sb, user.id).await.map_err(map_err)?;
        if total > sb.cfg.max_total_bytes_per_user {
            let _ = tokio::fs::remove_dir_all(&target).await;
            record_audit(&store, user.id, "sandbox_clone_failed");
            return Err(AuthError::Conflict(format!(
                "sandbox quota exceeded after clone: {total} > {} bytes; the cloned directory was removed",
                sb.cfg.max_total_bytes_per_user
            )));
        }
        let info = clone::list_repos(&git_canon)
            .await
            .into_iter()
            .find(|r| r.dest == dest);
        record_audit(&store, user.id, "sandbox_clone_ok");
        Ok(Json(json!({
            "ok": true,
            "sandbox_id": id,
            "account": account_name,
            "dest": dest,
            "remote": spec.clone_url(),
            "branch": info.as_ref().and_then(|i| i.branch.clone()).or(branch),
            "commit": info.as_ref().and_then(|i| i.commit.clone()),
            "size_bytes": info.as_ref().map(|i| i.size_bytes).unwrap_or(0),
            "depth": body.depth.unwrap_or(0),
            "duration_ms": outcome.duration_ms,
        }))
        .into_response())
    } else {
        // git removes its own partial clone on failure; clear a
        // leftover target just in case.
        if target.exists() {
            let _ = tokio::fs::remove_dir_all(&target).await;
        }
        record_audit(&store, user.id, "sandbox_clone_failed");
        Ok((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "git clone failed",
                "exit_code": outcome.exit_code,
                "timed_out": outcome.timed_out,
                "stderr": tail2k(&outcome.stderr),
            })),
        )
            .into_response())
    }
}

/// `GET /api/sandboxes/{id}/repos` — the git repos under `<root>/git`
/// with their current branch, remote, short commit and size.
pub async fn list_repos_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let Some(root) = resolve_for_chat(sb, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let repos = match tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await {
        Ok(canon) if canon.starts_with(&root) => clone::list_repos(&canon).await,
        _ => Vec::new(),
    };
    let count = repos.len();
    Ok(Json(json!({ "data": repos, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct RepoPath {
    pub id: String,
    pub dest: String,
}

/// `DELETE /api/sandboxes/{id}/repos/{dest}` — hard-delete one cloned
/// repo (confined under `<root>/git/`, symlink refused).
pub async fn delete_repo_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<RepoPath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    let root = resolved.root;
    let Ok(git_canon) = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await else {
        return Err(AuthError::NotFound);
    };
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    let target =
        clone::resolve_repo_for_delete(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&target))
        .await
        .map_err(|e| AuthError::Internal(format!("delete join error: {e}")))?
        .map_err(|e| AuthError::Internal(format!("cannot remove repo directory: {e}")))?;
    record_audit(&store, user.id, "sandbox_repo_delete_ok");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize)]
pub struct DiffQuery {
    pub base: Option<String>,
    pub format: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TreeQuery {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    pub path: String,
}

/// Shared response builder for the diff endpoints (sandbox + run):
/// JSON body or `application/x-patch` attachment.
pub fn diff_outcome_response(outcome: super::diff::DiffOutcome) -> Result<Response, AuthError> {
    match outcome {
        super::diff::DiffOutcome::Json(result) => Ok(Json(result).into_response()),
        super::diff::DiffOutcome::Patch {
            body,
            truncated: _,
            filename,
        } => Response::builder()
            .status(StatusCode::OK)
            .header(axum::http::header::CONTENT_TYPE, "application/x-patch")
            .header(
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            )
            .body(axum::body::Body::from(body))
            .map_err(|_| AuthError::Internal("diff response build failed".into())),
    }
}

/// `GET /api/sandboxes/{id}/repos/{dest}/diff?base=<ref>&format=json|patch`
/// — read-only diff of one cloned repo in the sandbox (plan
/// 1797854580000 phase 1). Ownership-checked, confined under the
/// sandbox root; `base` defaults to the clone-time commit, else HEAD.
pub async fn repo_diff_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME))
        .await
        .map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(&root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    let outcome = super::diff::diff_for_repo(
        &git_canon,
        &path.dest,
        q.base.as_deref(),
        q.format.as_deref(),
    )
    .await
    .map_err(AuthError::BadRequest)?;
    diff_outcome_response(outcome)
}

/// `GET /api/sandboxes/{id}/repos/{dest}/tree?path=<rel>` — one
/// directory level of a cloned repo (worktree explorer, plan
/// 1797927782729): dirs first, then files, alphabetical. Read-only,
/// ownership-checked, confined under the repo dir.
pub async fn repo_tree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<TreeQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let git_canon = git_dir_of(&resolved.root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let rel = q.path.unwrap_or_default();
    let result = tokio::task::spawn_blocking(move || super::tree::list_directory(&repo_dir, &rel))
        .await
        .map_err(|e| AuthError::Internal(format!("tree join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/file?path=<rel>` — read one
/// text file of a cloned repo (binary extensions refused, size and
/// line caps applied).
pub async fn repo_file_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<FileQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let git_canon = git_dir_of(&resolved.root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let rel = q.path.clone();
    let result =
        tokio::task::spawn_blocking(move || super::tree::read_file_content(&repo_dir, &rel))
            .await
            .map_err(|e| AuthError::Internal(format!("file join error: {e}")))?
            .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/status` — `git status
/// --porcelain=v1` of one cloned repo, parsed into `{path, status}`
/// entries (2-char XY code).
pub async fn repo_status_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let git_canon = git_dir_of(&resolved.root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let entries = super::tree::git_status(&repo_dir)
        .await
        .map_err(AuthError::BadRequest)?;
    Ok(Json(json!({ "data": entries })).into_response())
}

/// `GET /api/sandboxes/{id}/repos/{dest}/numstat?base=<ref>` —
/// lightweight per-file diff stats (no hunks) for the explorer's
/// `+X -Y` badges. Same base resolution as the diff endpoint.
pub async fn repo_numstat_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let git_canon = git_dir_of(&resolved.root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let repos = clone::list_repos(&git_canon).await;
    let info = repos.iter().find(|r| r.dest == path.dest);
    let base = super::diff::resolve_base(
        &repo_dir,
        q.base.as_deref(),
        info.and_then(|r| r.commit.as_deref()),
    )
    .await
    .map_err(AuthError::BadRequest)?;
    let result = super::tree::git_numstat(&repo_dir, &base)
        .await
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CiQuery {
    pub sha: Option<String>,
    pub refresh: Option<bool>,
}

/// `GET /api/sandboxes/{id}/repos/{dest}/ci?sha=<sha>&refresh=` —
/// read-only CI summary of one cloned repo: aggregated conclusion + workflow-run jobs with capped,
/// scrubbed log excerpts. Pure pass-through to GitHub at request
/// time; no CI state is stored server-side. `sha` defaults to the
/// repo HEAD. Ownership-checked, confined under the sandbox root.
pub async fn repo_ci_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<RepoPath>,
    axum::extract::Query(q): axum::extract::Query<CiQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let out = super::ci::ci_for_repo_dir(
        sb,
        user.id,
        &repo_dir,
        q.sha.as_deref(),
        q.refresh.unwrap_or(false),
    )
    .await?;
    Ok(Json(out).into_response())
}

/// `POST /api/sandboxes/{id}/repos/{dest}/pull {branch?}` — reset one
/// cloned repo to a clean state of its remote branch: fetch,
/// checkout (create if absent), `reset --hard`, `clean -fd`. Drops
/// local modifications and untracked files, which is why the UI
/// confirms first. Ownership-checked, confined under the sandbox root,
/// origin restricted to a credential-free http(s) URL.
pub async fn repo_pull_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<RepoPath>,
    Json(body): Json<PullBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;
    let repo_dir =
        super::diff::resolve_repo_dir(&git_canon, &path.dest).map_err(AuthError::BadRequest)?;
    let out = super::pull::pull_clean(
        sb,
        user.id,
        body.account.as_deref(),
        &repo_dir,
        body.branch.as_deref(),
        super::pull::DEFAULT_PULL_TIMEOUT_MS,
        super::pull::DEFAULT_MAX_PULL_OUTPUT_BYTES,
    )
    .await
    .map_err(AuthError::BadRequest)?;
    let ok = out.steps.last().map(|s| s.ok).unwrap_or(false);
    record_audit(
        &store,
        user.id,
        if ok {
            "sandbox_repo_pull_ok"
        } else {
            "sandbox_repo_pull_failed"
        },
    );
    Ok(Json(out).into_response())
}

#[derive(Debug, Deserialize)]
pub struct PullBody {
    pub branch: Option<String>,
    pub account: Option<String>,
}

/// Canonical `<root>/git` dir of a resolved sandbox, confinement
/// checked. Shared by the repo/worktree/diff/ci handlers.
async fn git_dir_of(root: &std::path::Path) -> Result<std::path::PathBuf, AuthError> {
    let git_canon = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME))
        .await
        .map_err(|_| AuthError::NotFound)?;
    if !git_canon.starts_with(root) {
        return Err(AuthError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    Ok(git_canon)
}

/// `GET /api/sandboxes/{id}/worktrees` — the per-run worktrees under
/// `<root>/runs/`: run id,
/// relative path, branch, head, capped size (`null` when the walk hit
/// its entry cap), dirty flag. Capped list, token-free local git.
pub async fn list_worktrees_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let Some(root) = resolve_for_chat(sb, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let worktrees = match tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await {
        Ok(canon) if canon.starts_with(&root) => {
            super::worktree::list_worktrees(&root, &canon).await
        }
        _ => Vec::new(),
    };
    let count = worktrees.len();
    Ok(Json(json!({ "data": worktrees, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct WorktreePath {
    pub id: String,
    pub run_id: String,
}

/// `DELETE /api/sandboxes/{id}/worktrees/{run_id}` — clear one run
/// worktree: local
/// `git worktree remove --force` + `worktree prune`, confinement
/// under `<root>/runs/`, CSRF on the mutation, per-user scoping. The
/// run row's `worktree` field is cleared too, so run deletion /
/// pruning cannot double-remove.
pub async fn delete_worktree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<WorktreePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let run_id = Uuid::parse_str(&path.run_id)
        .map_err(|_| AuthError::BadRequest("invalid run id".into()))?;
    let Some(resolved) = resolve_sandbox(sb, &store, user.id, id)
        .await
        .map_err(map_err)?
    else {
        return Err(AuthError::NotFound);
    };
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;
    let removed = super::worktree::remove_run_worktree(&root, &git_canon, run_id)
        .await
        .map_err(AuthError::BadRequest)?;
    if !removed {
        return Err(AuthError::NotFound);
    }
    store
        .for_user(user.id)
        .blueprints()
        .clear_worktree_if_sandbox(run_id, id)
        .await
        .map_err(AuthError::from)?;
    record_audit(&store, user.id, "sandbox_worktree_clear_ok");
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize)]
pub struct ProjectMapQuery {
    pub repo: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateChatWorktreeBody {
    pub session_id: Uuid,
    pub dest: String,
    #[serde(default)]
    pub base: Option<String>,
}

fn chat_worktree_err(e: &super::chat_worktree::ChatWorktreeError) -> AuthError {
    match e {
        super::chat_worktree::ChatWorktreeError::BadRequest(m) => AuthError::BadRequest(m.clone()),
        super::chat_worktree::ChatWorktreeError::Conflict(m) => AuthError::Conflict(m.clone()),
        super::chat_worktree::ChatWorktreeError::NotFound => AuthError::NotFound,
        super::chat_worktree::ChatWorktreeError::Internal(m) => AuthError::Internal(m.clone()),
    }
}

/// `POST /api/sandboxes/{id}/chat-worktrees` — create the chat-session
/// worktree: `<root>/worktrees/
/// <session_id>` on branch `nagent/chat-<session_id>`, from the clone
/// `dest`. The session must belong to the caller and be attached to
/// sandbox `:id` (a foreign or mismatched pair is an indistinguishable
/// 404); a session that already has a worktree is a 409. CSRF on the
/// mutation; local git verbs only, never pushed.
pub async fn create_chat_worktree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<IdPath>,
    Json(body): Json<CreateChatWorktreeBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    match super::chat_worktree::create(
        &store,
        sb,
        user.id,
        body.session_id,
        Some(id),
        &body.dest,
        body.base.as_deref(),
    )
    .await
    {
        Ok(binding) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_ok");
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "dest": binding.dest,
                    "path": super::worktree::chat_worktree_rel(body.session_id),
                    "branch": super::worktree::chat_branch(body.session_id),
                })),
            )
                .into_response())
        }
        Err(e) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_failed");
            Err(chat_worktree_err(&e))
        }
    }
}

/// `GET /api/sandboxes/{id}/chat-worktrees` — the chat-session
/// worktrees of the sandbox: session
/// id, repo `dest`, relative path, branch, head, capped size, dirty,
/// plus the session `title` (empty when the session has none).
/// Ownership-checked, token-free local git.
pub async fn list_chat_worktrees_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_id(&path)?;
    let worktrees = match super::chat_worktree::list(&store, sb, user.id, None, Some(id)).await {
        Ok(w) => w,
        Err(e) => return Err(chat_worktree_err(&e)),
    };
    // Session titles for the UI rows (best effort — an empty title
    // renders as the bare session id). Archived sessions are included:
    // a worktree row must keep its title even after the session was
    // archived.
    let titles: std::collections::HashMap<String, String> = store
        .for_user(user.id)
        .chat_sessions()
        .list_filtered(100, None, true)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| (s.id.to_string(), s.title))
        .collect();
    let data: Vec<Value> = worktrees
        .into_iter()
        .map(|w| {
            let mut entry = serde_json::to_value(&w).unwrap_or(json!({}));
            if let Some(obj) = entry.as_object_mut() {
                let title = titles.get(&w.session_id).cloned().unwrap_or_default();
                obj.insert("title".into(), json!(title));
            }
            entry
        })
        .collect();
    let count = data.len();
    Ok(Json(json!({ "data": data, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct ChatWorktreePath {
    pub id: String,
    pub session_id: String,
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/diff` — the
/// diff of a chat-session worktree (what the session changed there,
/// committed + uncommitted, against the creation commit). Read-only
/// git verbs only; JSON hunks or `application/x-patch` download.
pub async fn chat_worktree_diff_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let outcome = super::chat_worktree::diff(
        &store,
        sb,
        user.id,
        session_id,
        Some(id),
        q.base.as_deref(),
        q.format.as_deref(),
    )
    .await
    .map_err(|e| chat_worktree_err(&e))?;
    diff_outcome_response(outcome)
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/tree?path=<rel>`
/// — one directory level of a chat-session worktree (explorer, plan
/// 1797927782729).
pub async fn chat_worktree_tree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<TreeQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    let wt = resolved.wt.clone();
    let rel = q.path.unwrap_or_default();
    let result = tokio::task::spawn_blocking(move || super::tree::list_directory(&wt, &rel))
        .await
        .map_err(|e| AuthError::Internal(format!("tree join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/file?path=<rel>`
/// — read one text file of a chat-session worktree.
pub async fn chat_worktree_file_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<FileQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    let wt = resolved.wt.clone();
    let rel = q.path.clone();
    let result = tokio::task::spawn_blocking(move || super::tree::read_file_content(&wt, &rel))
        .await
        .map_err(|e| AuthError::Internal(format!("file join error: {e}")))?
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/status` —
/// `git status --porcelain=v1` of a chat-session worktree.
pub async fn chat_worktree_status_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    let entries = super::tree::git_status(&resolved.wt)
        .await
        .map_err(AuthError::BadRequest)?;
    Ok(Json(json!({ "data": entries })).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/numstat?base=<ref>`
/// — lightweight per-file diff stats of a chat-session worktree, same
/// base resolution as the worktree diff endpoint.
pub async fn chat_worktree_numstat_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
    axum::extract::Query(q): axum::extract::Query<DiffQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    let base = super::chat_worktree::resolve_diff_base(&resolved, q.base.as_deref())
        .await
        .map_err(|e| chat_worktree_err(&e))?;
    super::diff::validate_base(&base).map_err(AuthError::BadRequest)?;
    let result = super::tree::git_numstat(&resolved.wt, &base)
        .await
        .map_err(AuthError::BadRequest)?;
    Ok(Json(result).into_response())
}

#[derive(Debug, Deserialize)]
pub struct SyncBody {
    #[serde(default)]
    pub account: Option<String>,
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/sync` — fetch
/// the clone's origin and rebase the chat worktree's branch onto the
/// fresh upstream (the remote branch of the clone's current branch
/// when the fetch yields one, else the clone HEAD). A rebase conflict
/// leaves the worktree **stopped in the conflicted state** with the
/// file list reported, so the chat session can resolve it (`rebase` is
/// in `git_write_verbs`). CSRF + write capability; audit
/// `sandbox_chat_worktree_sync_ok` / `_failed`.
pub async fn chat_worktree_sync_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    Json(body): Json<SyncBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    let out = super::pull::sync_worktree(
        sb,
        user.id,
        body.account.as_deref(),
        &resolved.repo_dir,
        &resolved.wt,
        super::pull::DEFAULT_PULL_TIMEOUT_MS,
        super::pull::DEFAULT_MAX_PULL_OUTPUT_BYTES,
    )
    .await
    .map_err(AuthError::BadRequest)?;
    record_audit(
        &store,
        user.id,
        if out.ok {
            "sandbox_chat_worktree_sync_ok"
        } else {
            "sandbox_chat_worktree_sync_failed"
        },
    );
    Ok(Json(out).into_response())
}

/// `GET /api/sandboxes/{id}/chat-worktrees/{session_id}/checkpoints` —
/// the checkpoint commits of the chat worktree, newest first (plan
/// 1797985400000 H3). Read-only local git.
pub async fn chat_worktree_checkpoints_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<ChatWorktreePath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    let list = super::checkpoints::list_checkpoints(&resolved.wt)
        .await
        .map_err(AuthError::Internal)?;
    let count = list.len();
    Ok(Json(json!({ "data": list, "count": count })).into_response())
}

#[derive(Debug, Deserialize)]
pub struct CommitBody {
    pub files: Vec<String>,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct CommitMessageBody {
    /// The model full id (`provider/model`) the caller picked in the
    /// draft dialog's selector; `None` falls back to the instance
    /// default model. Routed through the same provider resolution as
    /// the chat proxy, so a per-user provider works here too.
    #[serde(default)]
    pub model: Option<String>,
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/commit-message`
/// — draft a commit message for the worktree's pending changes with
/// the caller's usual LLM selector (instance provider or a per-user
/// provider, resolved like the chat proxy). Read-only git verbs (the
/// same patch source as the diff drawer); never commits, never
/// pushes. CSRF-checked; the diff rides into the LLM prompt as DATA
/// and never enters an error path (AGENTS.md §6). The LLM check comes
/// first so a server without a wired provider answers before touching
/// the worktree.
pub async fn chat_worktree_commit_message_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    body: Option<Json<CommitMessageBody>>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let llm = state
        .llm
        .clone()
        .ok_or_else(|| AuthError::Internal("llm not wired".into()))?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let outcome = super::chat_worktree::diff(
        &store,
        sb,
        user.id,
        session_id,
        Some(id),
        None,
        Some("patch"),
    )
    .await
    .map_err(|e| chat_worktree_err(&e))?;
    let patch = match outcome {
        super::diff::DiffOutcome::Patch { body, .. } => body,
        super::diff::DiffOutcome::Json(_) => String::new(),
    };
    if patch.trim().is_empty() {
        return Err(AuthError::BadRequest(
            "worktree has no changes to describe".into(),
        ));
    }
    let resolved = crate::llm::resolve::resolve_upstream(
        Some(&llm),
        state.auth.as_ref(),
        Some(user.id),
        &headers,
        body.and_then(|b| b.model.clone())
            .filter(|m| !m.trim().is_empty()),
    )
    .await
    .map_err(|e| match e {
        crate::llm::LlmError::Disabled => AuthError::Internal("llm not wired".into()),
        crate::llm::LlmError::BadRequest(msg) => AuthError::BadRequest(msg),
        crate::llm::LlmError::ModelNotFound { name, .. } => {
            AuthError::BadRequest(format!("model `{name}` not found"))
        }
        // Status-only on purpose: the upstream body can echo prompt
        // content or credentials (AGENTS.md §6).
        _ => AuthError::BadGateway("llm upstream".into()),
    })?;
    let message =
        match super::commit_message::draft(&llm, &resolved.cfg, &resolved.model, &patch).await {
            Ok(m) => m,
            Err(super::commit_message::DraftError::Upstream(status)) => {
                return Err(AuthError::BadGateway(match status {
                    Some(s) => format!("llm upstream {s}"),
                    None => "llm transport".to_string(),
                }));
            }
            Err(super::commit_message::DraftError::Empty) => {
                return Err(AuthError::BadGateway("llm returned no message".into()));
            }
        };
    Ok(Json(json!({ "message": message })).into_response())
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/commit` —
/// stage the named files and create a local commit in the chat
/// worktree, authored by the caller (name + email from the auth
/// record, passed per-command). Local git only, never pushed
/// (AGENTS.md §7). CSRF + write capability; audit
/// `sandbox_chat_worktree_commit_ok` / `_failed`.
pub async fn chat_worktree_commit_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    Json(body): Json<CommitBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    match super::chat_worktree::commit(
        &store,
        sb,
        user.id,
        session_id,
        Some(id),
        &super::chat_worktree::CommitRequest {
            files: &body.files,
            message: &body.message,
            user_name: &user.display_name,
            user_email: &user.email,
        },
    )
    .await
    {
        Ok(sha) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_commit_ok");
            Ok(Json(json!({ "ok": true, "sha": sha })).into_response())
        }
        Err(e) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_commit_failed");
            Err(chat_worktree_err(&e))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PublishBody {
    pub message: String,
    #[serde(default)]
    pub pr_title: Option<String>,
    #[serde(default)]
    pub pr_body: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish` —
/// the deterministic publish pipeline: squash the session's work into
/// one commit (a `refs/nagent/pre-publish/<sid>` backup ref keeps the
/// pre-squash HEAD reachable), rebase onto the fresh upstream default
/// branch, push, and open a **draft** PR. The push happens only on
/// this explicit user action, with the caller's vault token riding
/// the clone askpass posture — the chat agent itself never pushes. A
/// rebase conflict parks the pipeline (`status = "conflict"`) for the
/// chat session to fix; `publish/resume` continues. CSRF + write
/// capability; audit `sandbox_chat_worktree_publish_ok` / `_conflict`
/// / `_failed`.
pub async fn chat_worktree_publish_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    Json(body): Json<PublishBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    match super::publish::publish(
        &store,
        sb,
        user.id,
        session_id,
        Some(id),
        &super::publish::PublishRequest {
            message: &body.message,
            pr_title: body.pr_title.as_deref(),
            pr_body: body.pr_body.as_deref(),
            branch: body.branch.as_deref(),
            account: body.account.as_deref(),
            user_name: &user.display_name,
            user_email: &user.email,
        },
    )
    .await
    {
        Ok(out) => {
            let kind = if out.status == "conflict" {
                "sandbox_chat_worktree_publish_conflict"
            } else {
                "sandbox_chat_worktree_publish_ok"
            };
            record_audit(&store, user.id, kind);
            Ok(Json(out).into_response())
        }
        Err(e) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_publish_failed");
            Err(chat_worktree_err(&e))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PublishResumeBody {
    pub pr_title: String,
    #[serde(default)]
    pub pr_body: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish/resume` —
/// continue a parked publish: finish a resolved rebase (`--continue`)
/// or verify the chat already finished it, then push + draft PR.
/// Refuses when no publish is parked, when conflicts remain, or when
/// the rebase was aborted. CSRF + write capability; audit
/// `sandbox_chat_worktree_publish_resume_ok` / `_conflict` / `_failed`.
pub async fn chat_worktree_publish_resume_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    Json(body): Json<PublishResumeBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    match super::publish::resume(
        &store,
        sb,
        user.id,
        session_id,
        Some(id),
        &super::publish::ResumeRequest {
            pr_title: &body.pr_title,
            pr_body: body.pr_body.as_deref(),
            branch: body.branch.as_deref(),
            account: body.account.as_deref(),
            user_name: &user.display_name,
            user_email: &user.email,
        },
    )
    .await
    {
        Ok(out) => {
            let kind = if out.status == "conflict" {
                "sandbox_chat_worktree_publish_resume_conflict"
            } else {
                "sandbox_chat_worktree_publish_resume_ok"
            };
            record_audit(&store, user.id, kind);
            Ok(Json(out).into_response())
        }
        Err(e) => {
            record_audit(
                &store,
                user.id,
                "sandbox_chat_worktree_publish_resume_failed",
            );
            Err(chat_worktree_err(&e))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RestoreCheckpointBody {
    pub sha: String,
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/checkpoints/restore`
/// — reset the chat worktree to one of its checkpoints (plan
/// 1797985400000 H3). Destructive (commits after the checkpoint are
/// discarded) — CSRF + write capability; the UI confirms first.
pub async fn chat_worktree_restore_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
    Json(body): Json<RestoreCheckpointBody>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    let resolved =
        super::chat_worktree::resolve_worktree(&store, sb, user.id, session_id, Some(id))
            .await
            .map_err(|e| chat_worktree_err(&e))?;
    if !resolved.write {
        return Err(AuthError::Forbidden);
    }
    super::checkpoints::restore_checkpoint(&resolved.wt, &body.sha)
        .await
        .map_err(AuthError::BadRequest)?;
    record_audit(&store, user.id, "sandbox_chat_worktree_restore_ok");
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `DELETE /api/sandboxes/{id}/chat-worktrees/{session_id}` — remove
/// one chat-session worktree: local
/// `git worktree remove --force` + `worktree prune`, confinement
/// under `<root>/worktrees/`, CSRF on the mutation, and the
/// `chat_sessions.worktree` row cleared so a later create can re-use
/// the session.
pub async fn delete_chat_worktree_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    headers: HeaderMap,
    Path(path): Path<ChatWorktreePath>,
) -> Result<Response, AuthError> {
    check_csrf(&headers, &user)?;
    let sb = sandboxes_state(&state)?;
    let store = auth_store(&state)?;
    let id = parse_uuid(&path.id)?;
    let session_id = Uuid::parse_str(&path.session_id)
        .map_err(|_| AuthError::BadRequest("invalid session id".into()))?;
    match super::chat_worktree::remove(&store, sb, user.id, session_id, Some(id)).await {
        Ok(true) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_ok");
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Ok(false) => Err(AuthError::NotFound),
        Err(e) => {
            record_audit(&store, user.id, "sandbox_chat_worktree_failed");
            Err(chat_worktree_err(&e))
        }
    }
}

/// `GET /api/sandboxes/{id}/project-map?repo=<dest>` (or `?path=<rel>`
/// for a non-git subdir) — the cached project map of one project root
/// in the sandbox: detected ecosystem
/// and suggested commands (`not_allowed` flags included), computed
/// and stored on miss, served from the cache while fresh. Read-only,
/// ownership-checked, confined under the sandbox root.
pub async fn project_map_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
    axum::extract::Query(q): axum::extract::Query<ProjectMapQuery>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let Some(root) = resolve_for_chat(sb, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let (project_root, repo) = match (q.repo.as_deref(), q.path.as_deref()) {
        (Some(dest), _) => {
            let dest = dest.trim();
            if dest.is_empty() {
                return Err(AuthError::BadRequest("empty repo".into()));
            }
            let git_canon = git_dir_of(&root).await?;
            let repos = clone::list_repos(&git_canon).await;
            if !repos.iter().any(|r| r.dest == dest) {
                return Err(AuthError::BadRequest(format!("unknown repo `{dest}`")));
            }
            let dir =
                super::diff::resolve_repo_dir(&git_canon, dest).map_err(AuthError::BadRequest)?;
            (dir, Some(dest.to_string()))
        }
        (None, Some(rel)) => {
            let dir = super::project_map::resolve_subdir(&root, rel.trim())
                .map_err(AuthError::BadRequest)?;
            (dir, None)
        }
        (None, None) => {
            return Err(AuthError::BadRequest("pass `repo` or `path`".into()));
        }
    };
    let (map, cached) =
        super::project_map::get_or_compute(sb, user.id, &project_root, repo.as_deref())
            .await
            .map_err(AuthError::BadRequest)?;
    Ok(Json(json!({ "map": map, "cached": cached })).into_response())
}

/// `GET /api/sandboxes/{id}/project-maps` — the project maps of every
/// clone in the sandbox (compute-on-miss per repo, capped at 25), each
/// labeled with its `repo` dest.
pub async fn project_maps_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Path(path): Path<IdPath>,
) -> Result<Response, AuthError> {
    let sb = sandboxes_state(&state)?;
    let id = parse_id(&path)?;
    let Some(root) = resolve_for_chat(sb, user.id, id).await.map_err(map_err)? else {
        return Err(AuthError::NotFound);
    };
    let maps =
        super::project_map::maps_for_root(sb, user.id, &root, super::project_map::MAX_LISTED_MAPS)
            .await;
    let count = maps.len();
    Ok(Json(json!({ "data": maps, "count": count })).into_response())
}

pub fn build_sandboxes_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    if state.sandboxes.is_none() {
        return Router::new();
    }
    Router::new()
        .route("/api/sandboxes", get(list_handler).post(create_handler))
        .route(
            "/api/sandboxes/{id}",
            get(get_handler)
                .patch(rename_handler)
                .delete(delete_handler),
        )
        .route("/api/sandboxes/{id}/clone", post(clone_handler))
        .route("/api/sandboxes/{id}/repos", get(list_repos_handler))
        .route(
            "/api/sandboxes/{id}/repos/{dest}/diff",
            get(repo_diff_handler),
        )
        .route(
            "/api/sandboxes/{id}/repos/{dest}/tree",
            get(repo_tree_handler),
        )
        .route(
            "/api/sandboxes/{id}/repos/{dest}/file",
            get(repo_file_handler),
        )
        .route(
            "/api/sandboxes/{id}/repos/{dest}/status",
            get(repo_status_handler),
        )
        .route(
            "/api/sandboxes/{id}/repos/{dest}/numstat",
            get(repo_numstat_handler),
        )
        .route("/api/sandboxes/{id}/repos/{dest}/ci", get(repo_ci_handler))
        .route(
            "/api/sandboxes/{id}/repos/{dest}/pull",
            post(repo_pull_handler),
        )
        .route(
            "/api/sandboxes/{id}/repos/{dest}",
            delete(delete_repo_handler),
        )
        .route("/api/sandboxes/{id}/project-map", get(project_map_handler))
        .route(
            "/api/sandboxes/{id}/project-maps",
            get(project_maps_handler),
        )
        .route("/api/sandboxes/{id}/worktrees", get(list_worktrees_handler))
        .route(
            "/api/sandboxes/{id}/worktrees/{run_id}",
            delete(delete_worktree_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees",
            get(list_chat_worktrees_handler).post(create_chat_worktree_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}",
            delete(delete_chat_worktree_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/diff",
            get(chat_worktree_diff_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/tree",
            get(chat_worktree_tree_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/file",
            get(chat_worktree_file_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/status",
            get(chat_worktree_status_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/numstat",
            get(chat_worktree_numstat_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/sync",
            post(chat_worktree_sync_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/commit",
            post(chat_worktree_commit_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/commit-message",
            post(chat_worktree_commit_message_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/publish",
            post(chat_worktree_publish_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/publish/resume",
            post(chat_worktree_publish_resume_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/checkpoints",
            get(chat_worktree_checkpoints_handler),
        )
        .route(
            "/api/sandboxes/{id}/chat-worktrees/{session_id}/checkpoints/restore",
            post(chat_worktree_restore_handler),
        )
        .route(
            "/v1/chat/session/{sid}",
            get(get_session_handler).patch(set_session_handler),
        )
        .with_state(state)
}
