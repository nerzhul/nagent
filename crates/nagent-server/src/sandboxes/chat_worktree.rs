//! Chat-session worktrees: the
//! service layer shared by the HTTP routes
//! (`/api/sandboxes/{id}/chat-worktrees*`) and the `local_git_worktree`
//! agent tool.
//!
//! Layout: `<sandbox_root>/worktrees/<session_id>` on local branch
//! `nagent/chat-<session_id>`, created from one clone under
//! `<root>/git/<dest>`. One worktree per chat session in v1 — the
//! session picks one `dest` at create time and keeps it (re-create
//! after removal). The binding lives in `chat_sessions.worktree`
//! as JSON `{"dest": …, "name": …}`.
//!
//! Every git call goes through [`worktree::git_wt`]-shaped scrubbed
//! spawns (local verbs only, hermetic env, never pushed — AGENTS.md
//! §7); no `worktree` verb is added to `[sandboxes].git_write_verbs`,
//! so this module is the only way chat worktrees come into existence
//! and policy stays auditable in one place.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{SandboxesState, clone, diff, worktree};

/// The persisted `chat_sessions.worktree` binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWorktreeBinding {
    /// Repo clone directory under `<root>/git/`.
    pub dest: String,
    /// Directory name under `<root>/worktrees/` (the session id).
    pub name: String,
    /// The commit the worktree was created at (its diff base). Stored
    /// so the diff endpoint stays exact even when the clone moves on;
    /// `None` on rows written before this field existed — the diff
    /// endpoint then falls back to the merge-base with the clone HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl ChatWorktreeBinding {
    /// Serialize for the `chat_sessions.worktree` column.
    pub fn to_row(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("cannot encode binding: {e}"))
    }

    /// Parse the column value; `None` on anything malformed (the row
    /// is then treated as absent and re-creation is allowed).
    pub fn from_row(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }
}

/// Service-level failure, mapped to HTTP status by the routes and to
/// [`nagent_agents::agents::AgentError`] by the tool impl.
#[derive(Debug, thiserror::Error)]
pub enum ChatWorktreeError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("chat session not found")]
    NotFound,
    #[error("{0}")]
    Internal(String),
}

impl ChatWorktreeError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Conflict(_) => 409,
            Self::NotFound => 404,
            Self::Internal(_) => 500,
        }
    }
}

impl From<String> for ChatWorktreeError {
    fn from(m: String) -> Self {
        Self::BadRequest(m)
    }
}

/// Verify the session belongs to `user_id` and resolve the sandbox
/// it is attached to. `expected_sandbox` (the route's `:id`) must
/// match the session's own binding when given — a foreign or
/// mismatched pair answers [`ChatWorktreeError::NotFound`] so
/// cross-user probes stay indistinguishable.
async fn resolve_session_sandbox(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
) -> Result<(super::ResolvedSandbox, Uuid), ChatWorktreeError> {
    let sessions = store.for_user(user_id).chat_sessions();
    let sid = session_id.to_string();
    sessions
        .touch_and_verify(session_id)
        .await
        .map_err(|_| ChatWorktreeError::NotFound)?;
    let sandbox_id = sessions
        .get_sandbox(&sid)
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?
        .ok_or_else(|| ChatWorktreeError::BadRequest("session has no sandbox attached".into()))?;
    if let Some(expected) = expected_sandbox
        && expected != sandbox_id
    {
        return Err(ChatWorktreeError::NotFound);
    }
    let resolved = super::resolve_sandbox(sb, store, user_id, sandbox_id)
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?
        .ok_or(ChatWorktreeError::NotFound)?;
    Ok((resolved, sandbox_id))
}

/// Canonical `git/` dir of the sandbox root, confined under the root.
async fn git_dir_of(root: &std::path::Path) -> Result<std::path::PathBuf, ChatWorktreeError> {
    let git = root.join(clone::GIT_DIR_NAME);
    let canon = tokio::fs::canonicalize(&git)
        .await
        .map_err(|_| ChatWorktreeError::BadRequest("sandbox has no git/ dir".into()))?;
    if !canon.starts_with(root) {
        return Err(ChatWorktreeError::Internal(
            "sandbox git/ dir escaped the root".into(),
        ));
    }
    Ok(canon)
}

/// Create the chat worktree of `session_id` from the clone `dest`
/// (based on `base`, default the clone `HEAD`), record the binding
/// row, and return it. Refuses when the session already has a
/// worktree ([`ChatWorktreeError::Conflict`]) — removal first, then
/// re-create.
pub async fn create(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
    dest: &str,
    base: Option<&str>,
) -> Result<ChatWorktreeBinding, ChatWorktreeError> {
    let dest = dest.trim();
    if dest.is_empty() {
        return Err(ChatWorktreeError::BadRequest("empty repo dest".into()));
    }
    if let Some(base) = base {
        diff::validate_base(base).map_err(ChatWorktreeError::BadRequest)?;
    }
    let (resolved, _) =
        resolve_session_sandbox(store, sb, user_id, session_id, expected_sandbox).await?;
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;

    let sessions = store.for_user(user_id).chat_sessions();
    let sid = session_id.to_string();
    let existing = sessions
        .get_worktree(&sid)
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?;
    if existing.is_some() {
        return Err(ChatWorktreeError::Conflict(
            "session already has a worktree — remove it first".into(),
        ));
    }

    let repo_dir =
        diff::resolve_repo_dir(&git_canon, dest).map_err(ChatWorktreeError::BadRequest)?;
    let path = worktree::create_chat_worktree(&repo_dir, &root, session_id, base).await?;
    // Record the creation commit as the diff base: a fresh worktree
    // sits exactly at it, and storing it keeps the diff endpoint exact
    // even after the clone moves on (rows without it fall back to the
    // merge-base with the clone HEAD).
    let base_sha = worktree::git_wt(&path, &["rev-parse", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string());
    let binding = ChatWorktreeBinding {
        dest: dest.to_string(),
        name: session_id.to_string(),
        base: base_sha,
    };
    let row = binding.to_row()?;
    let updated = sessions
        .set_worktree(&sid, Some(&row))
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?;
    if updated == 0 {
        // The worktree exists on disk but the row vanished mid-flight
        // (concurrent session delete): clean up so no orphan remains.
        let _ = worktree::remove_chat_worktree(&root, &git_canon, session_id).await;
        return Err(ChatWorktreeError::NotFound);
    }
    tracing::debug!(
        session_id = %session_id,
        dest = %dest,
        path = %path.display(),
        "chat worktree created"
    );
    Ok(binding)
}

/// List the chat worktrees of the sandbox `session_id` is attached
/// to (the route's `:id` sandbox when given), each entry labelled
/// with its repo `dest`.
pub async fn list(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Option<Uuid>,
    expected_sandbox: Option<Uuid>,
) -> Result<Vec<worktree::ChatWorktreeInfo>, ChatWorktreeError> {
    let (resolved, _) = match session_id {
        Some(sid) => resolve_session_sandbox(store, sb, user_id, sid, expected_sandbox).await?,
        None => {
            let sandbox_id = expected_sandbox.ok_or(ChatWorktreeError::BadRequest(
                "pass a session id or a sandbox id".into(),
            ))?;
            let resolved = super::resolve_sandbox(sb, store, user_id, sandbox_id)
                .await
                .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?
                .ok_or(ChatWorktreeError::NotFound)?;
            (resolved, sandbox_id)
        }
    };
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;
    Ok(worktree::list_chat_worktrees(&root, &git_canon).await)
}

/// Remove the chat worktree of `session_id` (local verbs only) and
/// clear its binding row. Returns `Ok(false)` when the session had
/// no worktree.
pub async fn remove(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
) -> Result<bool, ChatWorktreeError> {
    let (resolved, _) =
        resolve_session_sandbox(store, sb, user_id, session_id, expected_sandbox).await?;
    let root = resolved.root;
    let git_canon = git_dir_of(&root).await?;
    let removed = worktree::remove_chat_worktree(&root, &git_canon, session_id).await?;
    let sessions = store.for_user(user_id).chat_sessions();
    sessions
        .set_worktree(&session_id.to_string(), None)
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?;
    Ok(removed)
}

/// Diff base of a chat worktree: the explicit `base` when given, else
/// the stored creation sha, else the merge-base of the worktree HEAD
/// and the clone HEAD (rows written before the base field fell back to
/// the merge-base). Shared by the diff endpoint and the explorer
/// numstat endpoint so badges and hunks always use the same base.
pub async fn resolve_diff_base(
    resolved: &ResolvedWorktree,
    base: Option<&str>,
) -> Result<String, ChatWorktreeError> {
    if let Some(b) = base {
        return Ok(b.to_string());
    }
    if let Some(stored) = resolved.binding.base.as_deref() {
        return Ok(stored.to_string());
    }
    let main_head = worktree::git_wt(&resolved.repo_dir, &["rev-parse", "HEAD"])
        .await
        .map_err(ChatWorktreeError::Internal)?;
    let mb = worktree::git_wt(&resolved.wt, &["merge-base", "HEAD", main_head.trim()])
        .await
        .map_err(ChatWorktreeError::Internal)?;
    Ok(mb.trim().to_string())
}

/// Diff of the chat worktree of `session_id`: everything the session
/// changed there (committed + uncommitted) against the commit the
/// worktree was created at. The base is the stored creation sha when
/// the row carries it; rows written before that field fell back to the
/// merge-base of the worktree HEAD and the clone HEAD (same rule as
/// the per-run worktree diff). Read-only
/// git verbs only; the worktree path is canonicalised and confined
/// under the sandbox root before any git call.
pub async fn diff(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
    base: Option<&str>,
    format: Option<&str>,
) -> Result<diff::DiffOutcome, ChatWorktreeError> {
    let resolved = resolve_worktree(store, sb, user_id, session_id, expected_sandbox).await?;
    let base = resolve_diff_base(&resolved, base).await?;

    diff::diff_for_dir(
        &resolved.wt,
        &resolved.binding.dest,
        Some(&base),
        None,
        format,
    )
    .await
    .map_err(ChatWorktreeError::BadRequest)
}

pub(crate) const MAX_COMMIT_MESSAGE_CHARS: usize = 2_000;

/// Validate one path argument for `git add`: relative, no `..`, no
/// leading dash (option injection), no control characters.
fn validate_commit_path(path: &str) -> Result<(), ChatWorktreeError> {
    let p = path.trim();
    if p.is_empty() || p.starts_with('-') || p.starts_with('/') {
        return Err(ChatWorktreeError::BadRequest(format!(
            "invalid path `{path}`"
        )));
    }
    if p.split('/').any(|seg| seg == "..") {
        return Err(ChatWorktreeError::BadRequest(format!(
            "path `{path}` escapes the worktree"
        )));
    }
    if p.chars().any(|c| c.is_control()) {
        return Err(ChatWorktreeError::BadRequest(format!(
            "invalid path `{path}`"
        )));
    }
    Ok(())
}

#[derive(Debug)]
pub struct CommitRequest<'a> {
    pub files: &'a [String],
    pub message: &'a str,
    pub user_name: &'a str,
    pub user_email: &'a str,
}

/// The committer identity rules shared by the commit route and the
/// publish pipeline: non-empty, no control characters (the values ride
/// `-c user.name=…` per-command args).
pub(crate) fn validate_committer_identity(
    name: &str,
    email: &str,
) -> Result<(), ChatWorktreeError> {
    let name = name.trim();
    let email = email.trim();
    if name.is_empty()
        || email.is_empty()
        || name.chars().any(|c| c.is_control())
        || email.chars().any(|c| c.is_control())
    {
        return Err(ChatWorktreeError::BadRequest(
            "invalid committer identity".into(),
        ));
    }
    Ok(())
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/commit` —
/// stage the named files and create a local commit authored by the
/// caller (identity passed per-command; the scrubbed `git_wt` env
/// carries no gitconfig). Local git verbs only, never pushed
/// (AGENTS.md §7). Returns the new HEAD sha.
pub async fn commit(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
    req: &CommitRequest<'_>,
) -> Result<String, ChatWorktreeError> {
    let message = req.message.trim();
    if message.is_empty() {
        return Err(ChatWorktreeError::BadRequest(
            "commit message must not be empty".into(),
        ));
    }
    if message.chars().count() > MAX_COMMIT_MESSAGE_CHARS {
        return Err(ChatWorktreeError::BadRequest(format!(
            "commit message exceeds {MAX_COMMIT_MESSAGE_CHARS} chars"
        )));
    }
    if req.files.is_empty() {
        return Err(ChatWorktreeError::BadRequest(
            "no files selected for commit".into(),
        ));
    }
    for f in req.files {
        validate_commit_path(f)?;
    }
    validate_committer_identity(req.user_name, req.user_email)?;
    let resolved = resolve_worktree(store, sb, user_id, session_id, expected_sandbox).await?;
    if !resolved.write {
        return Err(ChatWorktreeError::Conflict(
            "sandbox is read-only for this session".into(),
        ));
    }
    let mut add_args: Vec<&str> = vec!["add", "--"];
    for f in req.files {
        add_args.push(f.as_str());
    }
    worktree::git_wt(&resolved.wt, &add_args)
        .await
        .map_err(ChatWorktreeError::BadRequest)?;
    let name_arg = format!("user.name={}", req.user_name.trim());
    let email_arg = format!("user.email={}", req.user_email.trim());
    worktree::git_wt(
        &resolved.wt,
        &["-c", &name_arg, "-c", &email_arg, "commit", "-m", message],
    )
    .await
    .map_err(ChatWorktreeError::BadRequest)?;
    let sha = worktree::git_wt(&resolved.wt, &["rev-parse", "HEAD"])
        .await
        .map_err(ChatWorktreeError::Internal)?;
    Ok(sha.trim().to_string())
}

/// The resolved pieces every chat-worktree read/mutation needs: the
/// sandbox root, the canonical `git/` dir, the binding row (repo
/// `dest` + creation base) and the canonicalised, root-confined
/// worktree directory.
#[derive(Debug)]
pub struct ResolvedWorktree {
    pub root: std::path::PathBuf,
    pub git_canon: std::path::PathBuf,
    pub binding: ChatWorktreeBinding,
    pub wt: std::path::PathBuf,
    pub repo_dir: std::path::PathBuf,
    /// The effective write capability of the session's sandbox (the
    /// sync mutation requires it, like the repo Pull button).
    pub write: bool,
}

/// Resolve + confine the chat worktree of `session_id` (ownership and
/// the sandbox binding checked; the directory canonicalised and
/// verified under the sandbox root).
pub async fn resolve_worktree(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
) -> Result<ResolvedWorktree, ChatWorktreeError> {
    let (resolved, _) =
        resolve_session_sandbox(store, sb, user_id, session_id, expected_sandbox).await?;
    let root = resolved.root;
    let write = resolved.write;
    let git_canon = git_dir_of(&root).await?;
    let sessions = store.for_user(user_id).chat_sessions();
    let row = sessions
        .get_worktree(&session_id.to_string())
        .await
        .map_err(|e| ChatWorktreeError::Internal(e.to_string()))?
        .ok_or(ChatWorktreeError::NotFound)?;
    let binding = ChatWorktreeBinding::from_row(&row).ok_or(ChatWorktreeError::NotFound)?;
    let wt = worktree::chat_worktree_path(&root, session_id);
    let wt_canon = tokio::fs::canonicalize(&wt)
        .await
        .map_err(|_| ChatWorktreeError::NotFound)?;
    if !wt_canon.starts_with(&root) {
        return Err(ChatWorktreeError::Internal(
            "chat worktree escaped the sandbox root".into(),
        ));
    }
    let repo_dir =
        diff::resolve_repo_dir(&git_canon, &binding.dest).map_err(ChatWorktreeError::BadRequest)?;
    Ok(ResolvedWorktree {
        root,
        git_canon,
        binding,
        wt: wt_canon,
        repo_dir,
        write,
    })
}

/// Best-effort cleanup used by the session-delete cascade (plan
/// 1797899000000 W1 phase 1 item 4): removes the on-disk worktree of
/// a session row that is about to disappear, then nothing else — the
/// row itself is deleted by the caller. Never fails the delete.
pub async fn cleanup_session_worktree(
    store: &nagent_db::Db,
    sb: Option<&SandboxesState>,
    user_id: Uuid,
    session_id: Uuid,
) {
    let Some(sb) = sb else { return };
    let sessions = store.for_user(user_id).chat_sessions();
    let sid = session_id.to_string();
    let row = match sessions.get_worktree(&sid).await {
        Ok(Some(raw)) => raw,
        _ => return,
    };
    let Some(binding) = ChatWorktreeBinding::from_row(&row) else {
        return;
    };
    let sandbox_id = match sessions.get_sandbox(&sid).await {
        Ok(Some(id)) => id,
        _ => return,
    };
    let Ok(Some(resolved)) = super::resolve_sandbox(sb, store, user_id, sandbox_id).await else {
        return;
    };
    let root = resolved.root;
    let Ok(git_canon) = tokio::fs::canonicalize(root.join(clone::GIT_DIR_NAME)).await else {
        return;
    };
    if !git_canon.starts_with(&root) {
        return;
    }
    let session_uuid = Uuid::parse_str(&binding.name).unwrap_or(session_id);
    if let Err(e) = worktree::remove_chat_worktree(&root, &git_canon, session_uuid).await {
        tracing::warn!(session_id = %session_id, error = %e, "chat worktree cleanup failed");
    }
}

/// The JSON envelope the `local_git_worktree` tool returns for one
/// action (metadata only — never file contents, never credentials).
pub fn tool_envelope(action: &str, payload: Value) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("ok".into(), json!(true));
    map.insert("action".into(), json!(action));
    if let Value::Object(fields) = payload {
        for (k, v) in fields {
            map.insert(k, v);
        }
    }
    Value::Object(map)
}

/// Tool-facing view of [`create`]: resolves the sandbox from the
/// session (the LLM never sends one) and renders the binding.
pub async fn tool_create(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    dest: &str,
    base: Option<&str>,
) -> Result<Value, ChatWorktreeError> {
    let binding = create(store, sb, user_id, session_id, None, dest, base).await?;
    Ok(tool_envelope(
        "create",
        json!({
            "dest": binding.dest,
            "path": worktree::chat_worktree_rel(session_id),
            "branch": worktree::chat_branch(session_id),
        }),
    ))
}

/// Tool-facing view of [`list`]: the sandbox's chat worktrees, each
/// with its session binding, plus the repos available as `dest`.
pub async fn tool_list(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
) -> Result<Value, ChatWorktreeError> {
    let worktrees = list(store, sb, user_id, Some(session_id), None).await?;
    let (resolved, _) = resolve_session_sandbox(store, sb, user_id, session_id, None).await?;
    let git_canon = git_dir_of(&resolved.root).await?;
    let repos: Vec<Value> = clone::list_repos(&git_canon)
        .await
        .into_iter()
        .map(|r| json!({ "dest": r.dest, "branch": r.branch }))
        .collect();
    let current = worktrees
        .iter()
        .find(|w| w.session_id == session_id.to_string())
        .map(|w| {
            json!({
                "dest": w.dest,
                "path": w.path,
                "branch": w.branch,
                "head": w.head,
                "dirty": w.dirty,
            })
        });
    Ok(tool_envelope(
        "list",
        json!({ "repos": repos, "current": current }),
    ))
}

/// Tool-facing view of [`remove`].
pub async fn tool_remove(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
) -> Result<Value, ChatWorktreeError> {
    let removed = remove(store, sb, user_id, session_id, None).await?;
    Ok(tool_envelope("remove", json!({ "removed": removed })))
}

fn service_err(e: ChatWorktreeError) -> nagent_agents::agents::AgentError {
    use nagent_agents::agents::AgentError;
    match e {
        ChatWorktreeError::BadRequest(m) => AgentError::InvalidArguments(m),
        ChatWorktreeError::Conflict(m) => AgentError::AgentFailed(m),
        ChatWorktreeError::NotFound => AgentError::AgentFailed("chat session not found".into()),
        ChatWorktreeError::Internal(m) => AgentError::AgentFailed(m),
    }
}

/// Server-side [`nagent_agents::agents::ChatWorktreeSource`] impl
/// wraps the [`tool_create`] /
/// [`tool_list`] / [`tool_remove`] service functions so the
/// `local_git_worktree` tool and the HTTP routes share one code
/// path. Attached to the per-round `UserContext` by the tool loop
/// when `[sandboxes]` is enabled and the auth DB is wired.
#[derive(Debug)]
pub struct ChatWorktreeService {
    store: nagent_db::Db,
    sandboxes: SandboxesState,
}

impl ChatWorktreeService {
    pub fn new(store: nagent_db::Db, sandboxes: SandboxesState) -> Self {
        Self { store, sandboxes }
    }
}

#[async_trait::async_trait]
impl nagent_agents::agents::ChatWorktreeSource for ChatWorktreeService {
    async fn create(
        &self,
        user_id: Uuid,
        session_id: Uuid,
        dest: &str,
        base: Option<&str>,
    ) -> Result<Value, nagent_agents::agents::AgentError> {
        tool_create(
            &self.store,
            &self.sandboxes,
            user_id,
            session_id,
            dest,
            base,
        )
        .await
        .map_err(service_err)
    }

    async fn list(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<Value, nagent_agents::agents::AgentError> {
        tool_list(&self.store, &self.sandboxes, user_id, session_id)
            .await
            .map_err(service_err)
    }

    async fn remove(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<Value, nagent_agents::agents::AgentError> {
        tool_remove(&self.store, &self.sandboxes, user_id, session_id)
            .await
            .map_err(service_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_commit_path_accepts_relative_paths() {
        assert!(validate_commit_path("file.txt").is_ok());
        assert!(validate_commit_path("src/main.rs").is_ok());
        assert!(validate_commit_path("a/b/c/d.txt").is_ok());
        assert!(validate_commit_path("./file.txt").is_ok());
        assert!(validate_commit_path("file with spaces.txt").is_ok());
    }

    #[test]
    fn validate_commit_path_rejects_empty() {
        assert!(validate_commit_path("").is_err());
        assert!(validate_commit_path("   ").is_err());
    }

    #[test]
    fn validate_commit_path_rejects_absolute() {
        assert!(validate_commit_path("/etc/passwd").is_err());
        assert!(validate_commit_path("/abs/path").is_err());
    }

    #[test]
    fn validate_commit_path_rejects_option_injection() {
        assert!(validate_commit_path("--help").is_err());
        assert!(validate_commit_path("-rf").is_err());
    }

    #[test]
    fn validate_commit_path_rejects_parent_traversal() {
        assert!(validate_commit_path("../secret").is_err());
        assert!(validate_commit_path("foo/../../bar").is_err());
        assert!(validate_commit_path("a/../b").is_err());
    }

    #[test]
    fn validate_commit_path_rejects_control_chars() {
        assert!(validate_commit_path("file\n.txt").is_err());
        assert!(validate_commit_path("file\t.txt").is_err());
        assert!(validate_commit_path("file\0.txt").is_err());
    }
}
