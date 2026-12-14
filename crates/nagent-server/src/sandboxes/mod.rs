//! `sandboxes/` — per-user filesystem dev sandboxes (plan
//! 1796759253278, migration 0025).
//!
//! Each authenticated user can create named sandboxes; the on-disk
//! root is `<base_dir>/<user_id>/<sandbox_id>` under the
//! operator-configured `[sandboxes].base_dir`. Creation, deletion and
//! every later use re-canonicalise the root and require it to stay
//! under the canonical `base_dir` (a symlink swap of the directory is
//! refused). A sandbox can be attached to a chat session
//! (`chat_sessions.sandbox_id`) or to a task (`tasks.sandbox_id`); the
//! LLM proxy / task-run path resolves the id with an ownership check
//! and confines the `local_*` tools to that root for the request.
//!
//! This module owns the filesystem side (create/delete directories,
//! size walks for the quota); the DB rows go through
//! [`nagent_db::sandboxes`]. Rows and error strings never carry file
//! contents (AGENTS.md §6).

pub mod chat_worktree;
pub mod checkpoints;
pub mod ci;
pub mod clone;
pub mod diff;
pub mod project_map;
pub mod pull;
pub mod routes;
pub mod rules;
pub mod worktree;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use uuid::Uuid;

use crate::config::SandboxesConfig;
use crate::credentials::key::CredentialsKey;

/// Hard cap on the directory walk depth when summing sizes (mirrors
/// the local-fs listing cap).
pub const MAX_WALK_DEPTH: usize = 16;

/// Sub-state for the sandboxes subsystem. `None` when
/// `[sandboxes].enabled = false` (routes unmounted, feature flag off).
#[derive(Clone)]
pub struct SandboxesState {
    pub store: nagent_db::Db,
    pub cfg: SandboxesConfig,
    /// Canonicalised `base_dir` — every sandbox root must live under it.
    pub base_dir: PathBuf,
    /// Vault encryption key, needed by the UI clone route
    /// (`POST /api/sandboxes/:id/clone`, plan 1796827409303) to read
    /// the caller's GitHub account token. `None` in app states built
    /// without the credentials framework — the clone route then
    /// refuses with a clear error.
    pub credentials_key: Option<Arc<CredentialsKey>>,
    /// Shared GitHub API client used to probe repo access before a
    /// clone (same build as the dashboard routes).
    pub github: nagent_github::GithubClient,
    /// Cap on named accounts when parsing the `github.accounts`
    /// blob (mirrors `[agents.github].max_accounts`).
    pub github_max_accounts: usize,
}

impl std::fmt::Debug for SandboxesState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxesState")
            .field("base_dir", &self.base_dir)
            .field("enabled", &self.cfg.enabled)
            .field(
                "credentials_key",
                &self.credentials_key.as_ref().map(|_| "<key>"),
            )
            .field("github", &self.github)
            .finish()
    }
}

/// Build the sub-state. `None` when disabled; when enabled, the
/// `base_dir` must exist and canonicalise (boot-time fail-closed:
/// `SandboxesConfig::from_env_with_toml` already refuses
/// `enabled = true` without a `base_dir`, this is the second check on
/// the filesystem side).
/// Build the sub-state from the full runtime config for entry points
/// that do not own an `AppState` (first-admin bootstrap, the `auth`
/// CLI): same wiring as `app.rs` but without a vault credentials key.
/// `None` when the feature is off.
pub fn state_from_config(
    cfg: &crate::config::Config,
    store: nagent_db::Db,
) -> Option<SandboxesState> {
    build_sandboxes_state(&cfg.sandboxes, store, None, &cfg.agents.github)
}

pub fn build_sandboxes_state(
    cfg: &SandboxesConfig,
    store: nagent_db::Db,
    credentials_key: Option<Arc<CredentialsKey>>,
    agents_github: &crate::config::agents::GithubConfig,
) -> Option<SandboxesState> {
    if !cfg.enabled {
        return None;
    }
    let base_dir = cfg.base_dir.as_ref()?;
    let canonical = base_dir.canonicalize().ok()?;
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .ok()?;
    let github_cfg: nagent_github::GithubConfig = agents_github.clone().into();
    Some(SandboxesState {
        store,
        cfg: cfg.clone(),
        base_dir: canonical,
        credentials_key,
        github_max_accounts: github_cfg.max_accounts,
        github: nagent_github::GithubClient::new(github_cfg, http),
    })
}

/// Validate a sandbox name: 1..=64 chars of ASCII lowercase letters,
/// digits, `-`, `_` (same charset as blueprint/task names).
pub fn validate_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("name must be 1..=64 characters".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("name must be lowercase ASCII letters, digits, `-` or `_` only".into());
    }
    Ok(())
}

/// Create the sandbox directory `<base>/<user_id>/<id>` and the DB
/// row. The directory is created with `create_dir_all` (the per-user
/// parent may not exist yet), then canonicalised and required to sit
/// under the canonical `base_dir` — a symlinked component anywhere in
/// the path makes canonicalisation land outside and the check fails.
pub const DEFAULT_SANDBOX_NAME: &str = "default";

/// Create the user's `default` sandbox at account-creation time so
/// the sandbox pickers (task form, run form) always have an entry
/// when the feature is on. Idempotent: a user who already has a
/// `default` sandbox is left alone. Callers must treat a failure as
/// non-fatal (logged, never fails registration).
pub async fn provision_default_sandbox(
    state: &SandboxesState,
    store: &nagent_db::Db,
    user_id: Uuid,
) -> Result<(), SandboxError> {
    let existing = store.for_user(user_id).sandboxes().list().await?;
    if existing.iter().any(|r| r.name == DEFAULT_SANDBOX_NAME) {
        return Ok(());
    }
    create_sandbox(state, user_id, DEFAULT_SANDBOX_NAME).await?;
    Ok(())
}

pub async fn create_sandbox(
    state: &SandboxesState,
    user_id: Uuid,
    name: &str,
) -> Result<nagent_db::sandboxes::SandboxRow, SandboxError> {
    validate_name(name).map_err(SandboxError::InvalidName)?;
    let id = Uuid::new_v4();
    let dir = state
        .base_dir
        .join(user_id.to_string())
        .join(id.to_string());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| SandboxError::Io(format!("cannot create sandbox directory: {e}")))?;
    let canonical = tokio::fs::canonicalize(&dir)
        .await
        .map_err(|e| SandboxError::Io(format!("cannot canonicalise sandbox directory: {e}")))?;
    if !canonical.starts_with(&state.base_dir) {
        // Defensive: canonicalise resolved outside base_dir (symlink
        // in the path). Remove what we created and refuse.
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(SandboxError::Escape);
    }
    let row = state
        .store
        .for_user(user_id)
        .sandboxes()
        .create(nagent_db::sandboxes::NewSandbox {
            name: name.trim().to_string(),
            root: canonical.to_string_lossy().into_owned(),
        })
        .await
        .map_err(SandboxError::from)?;
    Ok(row)
}

/// Re-validate a stored root against the canonical `base_dir`.
/// Refuses when the directory was deleted or swapped for a symlink.
fn check_root_under_base(state: &SandboxesState, root: &str) -> Result<PathBuf, SandboxError> {
    let canonical = std::fs::canonicalize(root).map_err(|_| SandboxError::RootUnavailable)?;
    if !canonical.starts_with(&state.base_dir) {
        return Err(SandboxError::Escape);
    }
    Ok(canonical)
}

/// Hard-delete a sandbox: re-validate the root, `remove_dir_all`, then
/// delete the row. The UI confirmation happens client-side
/// (`window.nagentConfirm`); the server re-checks confinement here so
/// a swapped symlink cannot turn the delete into an arbitrary `rm`.
pub async fn delete_sandbox(
    state: &SandboxesState,
    user_id: Uuid,
    id: Uuid,
) -> Result<(), SandboxError> {
    let scoped = state.store.for_user(user_id).sandboxes();
    let Some(row) = scoped.get(id).await.map_err(SandboxError::from)? else {
        return Err(SandboxError::NotFound);
    };
    let canonical = check_root_under_base(state, &row.root)?;
    let dir = canonical.clone();
    tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir))
        .await
        .map_err(|e| SandboxError::Io(format!("delete join error: {e}")))?
        .map_err(|e| SandboxError::Io(format!("cannot remove sandbox directory: {e}")))?;
    scoped.delete(id).await.map_err(SandboxError::from)?;
    // Cached project maps of every clone under this root (migration
    // 0033) — prefix sweep so the rows do not outlive the directory.
    let prefix = format!("{}/", canonical.to_string_lossy());
    state
        .store
        .for_user(user_id)
        .project_maps()
        .delete_under(&prefix)
        .await
        .map_err(SandboxError::from)?;
    Ok(())
}

/// Depth-capped size walk of one directory (bytes of regular files).
fn dir_size_walk(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                // Count the symlink itself as zero; never follow.
                continue;
            }
            if ft.is_dir() {
                if depth < MAX_WALK_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
            } else if ft.is_file()
                && let Ok(meta) = entry.metadata()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Size of one sandbox root (0 when the directory is gone).
pub fn sandbox_size(state: &SandboxesState, root: &str) -> u64 {
    match check_root_under_base(state, root) {
        Ok(canonical) => dir_size_walk(&canonical),
        Err(_) => 0,
    }
}

/// Total bytes across all of the user's sandboxes — the quota base.
/// Walks are depth-capped; unreadable dirs count as 0.
pub async fn user_total_bytes(state: &SandboxesState, user_id: Uuid) -> Result<u64, SandboxError> {
    let roots = state
        .store
        .for_user(user_id)
        .sandboxes()
        .roots()
        .await
        .map_err(SandboxError::from)?;
    let state = Arc::new(state.clone());
    let total = tokio::task::spawn_blocking(move || {
        let mut total = 0u64;
        for root in &roots {
            if let Ok(canonical) = check_root_under_base(&state, root) {
                total = total.saturating_add(dir_size_walk(&canonical));
            }
        }
        total
    })
    .await
    .map_err(|e| SandboxError::Io(format!("quota walk join error: {e}")))?;
    Ok(total)
}

/// Ownership-checked resolve used by the LLM proxy and the task-run
/// path. Returns the canonical root. A foreign/unknown id is
/// indistinguishable from a missing one (`Ok(None)`).
pub async fn resolve_for_chat(
    state: &SandboxesState,
    user_id: Uuid,
    sandbox_id: Uuid,
) -> Result<Option<PathBuf>, SandboxError> {
    let Some(row) = state
        .store
        .for_user(user_id)
        .sandboxes()
        .resolve(sandbox_id)
        .await
        .map_err(SandboxError::from)?
    else {
        return Ok(None);
    };
    Ok(Some(check_root_under_base(state, &row.root)?))
}

/// A sandbox resolved for a task/chat run (plan 1796759253278):
/// canonical root + effective capabilities (global config, else the
/// user pref, else default true).
#[derive(Debug, Clone)]
pub struct ResolvedSandbox {
    pub id: Uuid,
    pub root: PathBuf,
    pub write: bool,
    pub exec_: bool,
    /// Per-sandbox opt-out for the project-rules injection (migration
    /// 0036, plan 1797985400000 H5).
    pub rules_opt_out: bool,
}

/// Resolve a sandbox id for a user with an ownership check and the
/// capability matrix. `Ok(None)` when the id is unknown / foreign.
pub async fn resolve_sandbox(
    state: &SandboxesState,
    store: &nagent_db::Db,
    user_id: Uuid,
    sandbox_id: Uuid,
) -> Result<Option<ResolvedSandbox>, SandboxError> {
    let Some(row) = state
        .store
        .for_user(user_id)
        .sandboxes()
        .resolve(sandbox_id)
        .await
        .map_err(SandboxError::from)?
    else {
        return Ok(None);
    };
    let root = check_root_under_base(state, &row.root)?;
    let prefs = store.for_user(user_id).preferences().get().await.ok();
    let write = state
        .cfg
        .write_enabled
        .or(prefs.as_ref().and_then(|p| p.sandbox_write))
        .unwrap_or(true);
    let exec_ = state
        .cfg
        .exec_enabled
        .or(prefs.as_ref().and_then(|p| p.sandbox_exec))
        .unwrap_or(true);
    Ok(Some(ResolvedSandbox {
        id: sandbox_id,
        root,
        write,
        exec_,
        rules_opt_out: row.rules_opt_out,
    }))
}

/// [`nagent_agents::agents::SandboxQuotaSource`] impl over the
/// sandboxes state (plan 1796759253278): refuses a write when the
/// user's current total across all their sandboxes plus the incoming
/// bytes would exceed `[sandboxes].max_total_bytes_per_user`. The
/// check runs at write time in the `local_*` write tools — there is
/// no background watcher, so a network-heavy `local_exec` can
/// overshoot between checks (documented limit).
pub struct QuotaSource {
    pub state: SandboxesState,
}

impl std::fmt::Debug for QuotaSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuotaSource")
            .field("base_dir", &self.state.base_dir)
            .finish()
    }
}

#[async_trait::async_trait]
impl nagent_agents::agents::SandboxQuotaSource for QuotaSource {
    async fn check_write(&self, user_id: Uuid, incoming_bytes: u64) -> Result<(), String> {
        let used = user_total_bytes(&self.state, user_id)
            .await
            .map_err(|e| format!("quota check failed: {e}"))?;
        let cap = self.state.cfg.max_total_bytes_per_user;
        if used.saturating_add(incoming_bytes) > cap {
            return Err(format!(
                "sandbox quota exceeded: {used} bytes already used across your sandboxes + \
                 {incoming_bytes} incoming bytes would pass the {cap}-byte per-user cap \
                 ([sandboxes].max_total_bytes_per_user); delete files or raise the cap"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("invalid sandbox name: {0}")]
    InvalidName(String),
    #[error("sandbox not found")]
    NotFound,
    #[error("sandbox root is not available (deleted or symlink-swapped)")]
    RootUnavailable,
    #[error("sandbox root escapes the configured base_dir")]
    Escape,
    #[error("io error: {0}")]
    Io(String),
    #[error("database error: {0}")]
    Db(nagent_db::Error),
    #[error("conflict: {0}")]
    Conflict(String),
}

impl From<nagent_db::Error> for SandboxError {
    fn from(e: nagent_db::Error) -> Self {
        match e {
            nagent_db::Error::Conflict(msg) => SandboxError::Conflict(msg),
            other => SandboxError::Db(other),
        }
    }
}
