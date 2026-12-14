//! Per-turn checkpoints + restore for chat-session worktrees (plan
//! 1797985400000 H3, on the W1 chat worktrees).
//!
//! Before each agent write round the tool loop commits the worktree's
//! current state with a `nagent-checkpoint:` message, so the session
//! always has a known-good restore point. The Sandboxes tab lists the
//! checkpoints and restores one with a single (destructive, confirmed)
//! click: `git reset --hard <sha>`.
//!
//! Local git verbs only through the `git_wt`-shaped scrubbed spawns
//! (`add` / `commit` / `reset` are all in `[sandboxes].git_write_verbs`
//! territory and stay inside the sandbox root); never pushed
//! (AGENTS.md §7 product invariant).

use serde::Serialize;

use super::worktree;

/// Message prefix marking a checkpoint commit. The agent's own commits
/// (via `local_exec` git) never carry it, so the prefix is the only
/// signal separating checkpoints from normal work.
pub const CHECKPOINT_PREFIX: &str = "nagent-checkpoint:";

/// Identity stamped on checkpoint commits. Checkpoints are system-
/// generated snapshots inside the sandbox worktree, not the user's
/// work — and the scrubbed `git_wt` env carries no gitconfig, so the
/// identity is passed per-command (never written to any config, and
/// never impersonating the user; AGENTS.md §7).
pub const CHECKPOINT_IDENTITY_ARGS: &[&str] = &[
    "-c",
    "user.name=nagent",
    "-c",
    "user.email=nagent@localhost",
];

/// Prepend the checkpoint identity to a git argument list — every
/// command that can create a commit (checkpoint, rebase) needs it
/// because the scrubbed env carries no gitconfig.
pub fn identity_args_with<'a>(args: &'a [&'a str]) -> Vec<&'a str> {
    let mut out = Vec::with_capacity(CHECKPOINT_IDENTITY_ARGS.len() + args.len());
    out.extend_from_slice(CHECKPOINT_IDENTITY_ARGS);
    out.extend_from_slice(args);
    out
}

/// The agent tools whose dispatch counts as a "write round" (plan
/// 1797985400000 H3): a round emitting any of them checkpoints the
/// chat worktree first.
pub const WRITE_TOOLS: &[&str] = &["local_write_file", "local_edit_file", "local_delete_file"];

/// One checkpoint as listed by the Sandboxes tab.
#[derive(Debug, Clone, Serialize)]
pub struct CheckpointInfo {
    pub sha: String,
    pub short: String,
    /// The `nagent-checkpoint: round N` message body.
    pub message: String,
    /// Committer timestamp (unix seconds).
    pub time: u64,
}

/// Commit the worktree's current state as a checkpoint when it carries
/// changes (tracked or untracked). Returns the new checkpoint sha, or
/// `Ok(None)` when the worktree is already clean — no empty commits.
pub async fn checkpoint_worktree(
    wt: &std::path::Path,
    round: u32,
) -> Result<Option<String>, String> {
    let status = worktree::git_wt(wt, &["status", "--porcelain"]).await?;
    if status.trim().is_empty() {
        return Ok(None);
    }
    worktree::git_wt(wt, &["add", "-A"]).await?;
    let message = format!("{CHECKPOINT_PREFIX} round {round}");
    let mut commit_args: Vec<&str> = Vec::with_capacity(CHECKPOINT_IDENTITY_ARGS.len() + 4);
    commit_args.extend_from_slice(CHECKPOINT_IDENTITY_ARGS);
    commit_args.push("commit");
    commit_args.push("-m");
    commit_args.push(&message);
    worktree::git_wt(wt, &commit_args).await?;
    let sha = worktree::git_wt(wt, &["rev-parse", "HEAD"]).await?;
    Ok(Some(sha.trim().to_string()))
}

/// List the checkpoint commits on the worktree's current branch,
/// newest first (capped at 50).
pub async fn list_checkpoints(wt: &std::path::Path) -> Result<Vec<CheckpointInfo>, String> {
    let log = worktree::git_wt(
        wt,
        &[
            "log",
            &format!("--grep={CHECKPOINT_PREFIX}"),
            "--fixed-strings",
            "--format=%H%x1f%h%x1f%ct%x1f%s",
            "-n",
            "50",
        ],
    )
    .await?;
    let mut out = Vec::new();
    for line in log.lines() {
        let mut parts = line.split('\x1f');
        let (Some(sha), Some(short), Some(time), Some(subject)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let message = subject
            .strip_prefix(CHECKPOINT_PREFIX)
            .unwrap_or(subject)
            .trim()
            .to_string();
        out.push(CheckpointInfo {
            sha: sha.to_string(),
            short: short.to_string(),
            message,
            time: time.parse().unwrap_or(0),
        });
    }
    Ok(out)
}

/// Restore the worktree to `sha` (destructive: commits after it are
/// discarded from the branch — that is the point of a restore). The
/// sha must be a commit reachable from the current HEAD.
pub async fn restore_checkpoint(wt: &std::path::Path, sha: &str) -> Result<(), String> {
    if !super::diff::validate_base(sha).is_ok() {
        return Err(format!("invalid checkpoint reference `{sha}`"));
    }
    let verify = worktree::git_wt(
        wt,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{sha}^{{commit}}"),
        ],
    )
    .await;
    if !matches!(verify, Ok(ref s) if s.trim().len() == 40) {
        return Err(format!(
            "checkpoint `{sha}` is not a commit of this worktree"
        ));
    }
    let ancestor = worktree::git_wt(wt, &["merge-base", "--is-ancestor", sha, "HEAD"]).await;
    if ancestor.is_err() {
        return Err(format!("checkpoint `{sha}` is not reachable from HEAD"));
    }
    worktree::git_wt(wt, &["reset", "--hard", sha]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn checkpoint_prefix_is_stable() {
        assert_eq!(super::CHECKPOINT_PREFIX, "nagent-checkpoint:");
    }
}
