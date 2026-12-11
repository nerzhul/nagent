//! Per-run git worktrees inside a dev sandbox (plan 1797854580000
//! phase 3, H3 run isolation).
//!
//! A run whose sandbox holds a git clone executes in a dedicated
//! worktree `<sandbox_root>/runs/<run_id>` on a local branch
//! `nagent/run-<run_id>`, so concurrent runs never share a working
//! tree and the run diff reads the worktree, not the clone. All git
//! calls are local and server-side with a scrubbed, hermetic
//! environment — no remote verb, no credential, no user git config
//! (AGENTS.md §6; the askpass guard of `clone.rs` is only needed for
//! network operations). Every worktree path is canonicalised and
//! required to stay under the canonical sandbox root.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use uuid::Uuid;

use super::{clone, diff};

/// Subdirectory of the sandbox root that holds run worktrees.
pub const RUNS_DIR_NAME: &str = "runs";
/// Cap on the worktree list response (plan item 7).
pub const MAX_WORKTREES_LISTED: usize = 100;

const GIT_WT_TIMEOUT_MS: u64 = 20_000;
const GIT_WT_CAP: usize = 64 * 1024;
const SIZE_WALK_ENTRY_CAP: usize = 20_000;

/// Local branch name of a run's worktree — always local; the product
/// invariant forbids pushing it (roadmap §5/§6, AGENTS.md §7).
pub fn run_branch(run_id: Uuid) -> String {
    format!("nagent/run-{}", run_id.simple())
}

/// Worktree path relative to the sandbox root, as stored in
/// `blueprint_runs.worktree` (migration 0029).
pub fn worktree_rel(run_id: Uuid) -> String {
    format!("{RUNS_DIR_NAME}/{run_id}")
}

/// Absolute worktree path for a run under the (canonical) sandbox root.
pub fn worktree_path(root: &Path, run_id: Uuid) -> PathBuf {
    root.join(RUNS_DIR_NAME).join(run_id.to_string())
}

async fn read_capped(reader: &mut tokio::process::ChildStdout) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > GIT_WT_CAP {
                    buf.extend_from_slice(&chunk[..GIT_WT_CAP - buf.len()]);
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    buf
}

async fn read_capped_err(reader: &mut tokio::process::ChildStderr) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > GIT_WT_CAP {
                    buf.extend_from_slice(&chunk[..GIT_WT_CAP - buf.len()]);
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    buf
}

/// Run one git call in `dir` with a scrubbed, hermetic environment
/// and capped output. `Ok(stdout)` on success, `Err(stderr tail)` on
/// failure. Local operations need no credential; `env_clear` keeps
/// any server secret out of the child (AGENTS.md §6).
pub(crate) async fn git_wt(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", std::env::var_os("HOME").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    let mut child = cmd.spawn().map_err(|e| format!("git spawn failed: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take().ok_or("no stderr")?;
    let wait = async {
        let out = read_capped(&mut stdout).await;
        let err = read_capped_err(&mut stderr).await;
        let st = child.wait().await;
        (out, err, st)
    };
    let (out, err, st) = tokio::time::timeout(Duration::from_millis(GIT_WT_TIMEOUT_MS), wait)
        .await
        .map_err(|_| "git timed out".to_string())?;
    let st = st.map_err(|e| format!("git failed: {e}"))?;
    if !st.success() {
        let tail: String = String::from_utf8_lossy(&err)
            .chars()
            .rev()
            .take(2048)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return Err(format!("git exited {:?}: {}", st.code(), tail.trim()));
    }
    String::from_utf8(out).map_err(|e| format!("git output not utf-8: {e}"))
}

/// Depth-capped size walk; `None` when the entry cap is hit (the UI
/// then shows the size as unknown instead of blocking on a huge
/// worktree — plan open question 6).
fn dir_size_walk_capped(root: &Path, max_entries: usize) -> Option<u64> {
    let mut total = 0u64;
    let mut entries = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            entries += 1;
            if entries > max_entries {
                return None;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < super::MAX_WALK_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
            } else if ft.is_file()
                && let Ok(meta) = entry.metadata()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Some(total)
}

/// Create the per-run worktree of `run_id` from the clone at
/// `repo_dir`, based on `base` (default: the clone's `HEAD`). The
/// worktree lands at `<root>/runs/<run_id>` on local branch
/// `nagent/run-<run_id>`; the returned path is canonicalised and
/// verified to stay under `root`.
pub async fn create_run_worktree(
    repo_dir: &Path,
    root: &Path,
    run_id: Uuid,
    base: Option<&str>,
) -> Result<PathBuf, String> {
    let runs_dir = root.join(RUNS_DIR_NAME);
    tokio::fs::create_dir_all(&runs_dir)
        .await
        .map_err(|e| format!("cannot create runs/ dir: {e}"))?;
    let runs_canon = tokio::fs::canonicalize(&runs_dir)
        .await
        .map_err(|e| format!("cannot canonicalise runs/ dir: {e}"))?;
    if !runs_canon.starts_with(root) {
        return Err("runs/ dir escaped the sandbox root".into());
    }
    let target = runs_canon.join(run_id.to_string());
    if target.exists() {
        return Err(format!("a worktree for run {run_id} already exists"));
    }
    let base = match base {
        Some(b) => {
            diff::validate_base(b)?;
            b.to_string()
        }
        None => "HEAD".to_string(),
    };
    let base_sha = git_wt(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base}^{{commit}}"),
        ],
    )
    .await
    .map_err(|_| format!("base `{base}` does not resolve to a commit"))?
    .trim()
    .to_string();
    let branch = run_branch(run_id);
    let target_arg = target.to_string_lossy().into_owned();
    if let Err(e) = git_wt(
        repo_dir,
        &["worktree", "add", "-b", &branch, &target_arg, &base_sha],
    )
    .await
    {
        if target.exists() {
            let _ = tokio::fs::remove_dir_all(&target).await;
        }
        return Err(format!("git worktree add failed: {e}"));
    }
    let canon = tokio::fs::canonicalize(&target)
        .await
        .map_err(|e| format!("cannot canonicalise worktree: {e}"))?;
    if !canon.starts_with(&runs_canon) {
        let _ = tokio::fs::remove_dir_all(&canon).await;
        return Err("worktree escaped the sandbox root".into());
    }
    Ok(canon)
}

/// Remove one worktree (local verbs only): `worktree remove --force`
/// then `worktree prune`; a leftover directory is removed as a
/// fallback. The caller must have confined `wt` under the sandbox
/// root's `runs/` dir.
pub async fn remove_worktree_at(repo_dir: &Path, wt: &Path) -> Result<(), String> {
    if wt.exists() {
        let arg = wt.to_string_lossy().into_owned();
        let _ = git_wt(repo_dir, &["worktree", "remove", "--force", &arg]).await;
    }
    if wt.exists() {
        let _ = tokio::fs::remove_dir_all(wt).await;
    }
    let _ = git_wt(repo_dir, &["worktree", "prune"]).await;
    Ok(())
}

/// One run worktree as rendered by `GET /api/sandboxes/:id/worktrees`.
#[derive(Debug, Clone, Serialize)]
pub struct WorktreeInfo {
    pub run_id: String,
    /// Path relative to the sandbox root (`runs/<run_id>`).
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    /// `None` when the size walk hit its entry cap.
    pub size_bytes: Option<u64>,
    pub dirty: bool,
}

/// List the sandbox's run worktrees with branch/head/size/dirty
/// (size walk and status are computed per entry, capped).
pub async fn list_worktrees(root: &Path, git_canon: &Path) -> Vec<WorktreeInfo> {
    let runs_canon = match tokio::fs::canonicalize(root.join(RUNS_DIR_NAME)).await {
        Ok(c) if c.starts_with(root) => c,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for repo in clone::list_repos(git_canon).await {
        let Ok(repo_dir) = diff::resolve_repo_dir(git_canon, &repo.dest) else {
            continue;
        };
        let Ok(porcelain) = git_wt(&repo_dir, &["worktree", "list", "--porcelain"]).await else {
            continue;
        };
        let mut blocks: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        let mut cur: (Option<String>, Option<String>, Option<String>) = (None, None, None);
        for line in porcelain.lines().chain(std::iter::once("")) {
            if line.is_empty() {
                if let Some(wt) = cur.0.take() {
                    blocks.push((wt, cur.1.take(), cur.2.take()));
                }
                continue;
            }
            if let Some(p) = line.strip_prefix("worktree ") {
                cur.0 = Some(p.to_string());
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                cur.1 = Some(h.to_string());
            } else if let Some(b) = line.strip_prefix("branch ") {
                cur.2 = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        }
        for (wt, head, branch) in blocks {
            let Ok(canon) = std::fs::canonicalize(&wt) else {
                continue;
            };
            if !canon.starts_with(&runs_canon) {
                continue;
            }
            let Some(name) = canon.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let dirty = git_wt(&canon, &["status", "--porcelain"])
                .await
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let size_bytes = dir_size_walk_capped(&canon, SIZE_WALK_ENTRY_CAP);
            out.push(WorktreeInfo {
                run_id: name.to_string(),
                path: format!("{RUNS_DIR_NAME}/{name}"),
                branch,
                head: head.map(|h| h.chars().take(12).collect()),
                size_bytes,
                dirty,
            });
        }
    }
    out.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    out.truncate(MAX_WORKTREES_LISTED);
    out
}

/// Remove the worktree of `run_id` from whichever clone owns it.
/// Returns `Ok(false)` when no such worktree exists.
pub async fn remove_run_worktree(
    root: &Path,
    git_canon: &Path,
    run_id: Uuid,
) -> Result<bool, String> {
    let target = worktree_path(root, run_id);
    let runs_canon = tokio::fs::canonicalize(root.join(RUNS_DIR_NAME)).await.ok();
    for repo in clone::list_repos(git_canon).await {
        let Ok(repo_dir) = diff::resolve_repo_dir(git_canon, &repo.dest) else {
            continue;
        };
        let Ok(porcelain) = git_wt(&repo_dir, &["worktree", "list", "--porcelain"]).await else {
            continue;
        };
        for line in porcelain.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                let Ok(canon) = std::fs::canonicalize(p) else {
                    continue;
                };
                let under_runs = runs_canon
                    .as_ref()
                    .map(|rc| canon.starts_with(rc))
                    .unwrap_or(false);
                if under_runs && canon == target.canonicalize().unwrap_or(target.clone()) {
                    remove_worktree_at(&repo_dir, &canon).await?;
                    return Ok(true);
                }
            }
        }
    }
    // Stale entry: directory gone but git metadata may remain.
    for repo in clone::list_repos(git_canon).await {
        if let Ok(repo_dir) = diff::resolve_repo_dir(git_canon, &repo.dest) {
            let _ = git_wt(&repo_dir, &["worktree", "prune"]).await;
        }
    }
    Ok(false)
}

/// Short HEAD sha of a worktree (for the run `/ci` endpoint).
pub async fn worktree_head_sha(wt: &Path) -> Option<String> {
    git_wt(wt, &["rev-parse", "--short", "HEAD"])
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_and_rel_are_stable_and_safe() {
        let id = Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef").unwrap();
        assert_eq!(
            run_branch(id),
            "nagent/run-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            worktree_rel(id),
            "runs/01234567-89ab-cdef-0123-456789abcdef"
        );
        assert!(
            run_branch(id)
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '-')
        );
    }

    #[test]
    fn size_walk_reports_none_over_cap() {
        let dir = std::env::temp_dir().join(format!("nagent-wt-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
        }
        assert_eq!(dir_size_walk_capped(&dir, 100), Some(5));
        assert_eq!(dir_size_walk_capped(&dir, 2), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
