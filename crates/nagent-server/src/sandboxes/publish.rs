//! The deterministic publish pipeline for a chat-session worktree:
//! squash the session's work into ONE commit, rebase onto the fresh
//! upstream default branch, push, and open a **draft** pull request.
//!
//! Every step is a fixed git / API verb — the LLM never drives the
//! pipeline. It intervenes only when a step parks: a rebase conflict
//! leaves the rebase stopped for the chat session to resolve, and
//! [`resume`] continues once the conflicts are gone.
//!
//! Security posture:
//! - The push happens **only** on the user's explicit Publish click,
//!   with the caller's vault token riding the clone askpass posture
//!   (`GIT_ASKPASS` in a 0700 temp dir, scrubbed env and streams —
//!   same rules as `clone.rs` / `pull.rs`). The chat agent itself
//!   never pushes.
//! - The origin must parse through [`clone::parse_repo_spec`]
//!   (https, no embedded credentials, host in
//!   `[sandboxes.git].clone_hosts`) — the allow-list is what keeps
//!   the vault token away from arbitrary hosts. Everything fails
//!   closed **before** the first mutation, with the manual-push
//!   guidance in the error.
//! - The PR is always `draft: true` (the §9.3 ceiling: a human
//!   reviews and merges).

use std::path::Path;

use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use super::chat_worktree::{self, ChatWorktreeError, MAX_COMMIT_MESSAGE_CHARS, ResolvedWorktree};
use super::{SandboxesState, clone, pull};

const MAX_PR_TITLE_CHARS: usize = 256;
const MAX_PR_BODY_CHARS: usize = 20_000;

#[derive(Debug, Default, serde::Serialize)]
pub struct PublishOutcome {
    /// `published` or `conflict` (parked for the chat session).
    pub status: String,
    pub pr_url: Option<String>,
    pub pr_number: Option<u64>,
    pub branch: String,
    pub base_branch: String,
    pub commit_sha: Option<String>,
    pub backup_ref: Option<String>,
    pub conflicted_files: Vec<String>,
    pub message: String,
    pub steps: Vec<pull::PullStepView>,
}

#[derive(Debug)]
pub struct PublishRequest<'a> {
    pub message: &'a str,
    pub pr_title: Option<&'a str>,
    pub pr_body: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub account: Option<&'a str>,
    pub user_name: &'a str,
    pub user_email: &'a str,
}

#[derive(Debug)]
pub struct ResumeRequest<'a> {
    pub pr_title: &'a str,
    pub pr_body: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub account: Option<&'a str>,
    pub user_name: &'a str,
    pub user_email: &'a str,
}

fn bad_request(m: String) -> ChatWorktreeError {
    ChatWorktreeError::BadRequest(m)
}

fn internal(m: String) -> ChatWorktreeError {
    ChatWorktreeError::Internal(m)
}

fn default_pr_title(message: &str) -> String {
    message
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(MAX_PR_TITLE_CHARS)
        .collect()
}

fn validate_pr_fields(title: &str, body: Option<&str>) -> Result<(), ChatWorktreeError> {
    let t = title.trim();
    if t.is_empty() {
        return Err(bad_request("PR title must not be empty".into()));
    }
    if t.chars().count() > MAX_PR_TITLE_CHARS {
        return Err(bad_request(format!(
            "PR title exceeds {MAX_PR_TITLE_CHARS} chars"
        )));
    }
    if let Some(b) = body
        && b.chars().count() > MAX_PR_BODY_CHARS
    {
        return Err(bad_request(format!(
            "PR body exceeds {MAX_PR_BODY_CHARS} chars"
        )));
    }
    Ok(())
}

fn validate_branch_arg(branch: Option<&str>) -> Result<(), ChatWorktreeError> {
    if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
        clone::validate_branch(b).map_err(bad_request)?;
    }
    Ok(())
}

struct OriginTarget {
    owner: String,
    repo: String,
    token: SecretString,
}

/// Resolve the clone's origin into a publishable target. Every
/// failure carries the manual-push guidance and happens before any
/// mutation of the worktree.
async fn resolve_target(
    sb: &SandboxesState,
    user_id: Uuid,
    account: Option<&str>,
    repo_dir: &Path,
) -> Result<OriginTarget, ChatWorktreeError> {
    let url = pull::origin_url(repo_dir).await.ok_or_else(|| {
        bad_request(
            "the clone has no origin — publish needs an https origin on an allowed host; push manually from the chat session instead".into(),
        )
    })?;
    let spec = clone::parse_repo_spec(&url, &sb.cfg.git.clone_hosts).map_err(|e| {
        bad_request(format!(
            "the clone origin is not publishable ({e}) — push manually from the chat session instead"
        ))
    })?;
    let (_account_name, token) = clone::resolve_github_token(sb, user_id, account)
        .await
        .map_err(|e| match e {
            clone::TokenError::NotConfigured => bad_request(
                "no GitHub account configured — add one in Settings → Integrations (github), or push manually".into(),
            ),
            clone::TokenError::UnknownAccount(n) => {
                bad_request(format!("unknown GitHub account `{n}`"))
            }
            clone::TokenError::Vault(m) => {
                bad_request(format!("the saved github.accounts blob is invalid: {m}"))
            }
        })?;
    Ok(OriginTarget {
        owner: spec.owner,
        repo: spec.repo,
        token,
    })
}

/// The upstream default branch: the GitHub API `default_branch` when
/// reachable, else the clone's `origin/HEAD` symbolic ref.
async fn default_branch(
    sb: &SandboxesState,
    target: &OriginTarget,
    repo_dir: &Path,
    timeout_ms: u64,
    cap: usize,
) -> Result<String, ChatWorktreeError> {
    let path = format!("/repos/{}/{}", target.owner, target.repo);
    if let Ok(v) = sb.github.get(&target.token, &path, &[]).await
        && let Some(b) = v
            .get("default_branch")
            .and_then(|d| d.as_str())
            .filter(|s| !s.is_empty())
    {
        return Ok(b.to_string());
    }
    let head_ref = pull::run_git_local(
        repo_dir,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    if head_ref.ok() {
        let raw = head_ref.stdout.trim();
        let name = raw.strip_prefix("origin/").unwrap_or(raw);
        if !name.is_empty() {
            return Ok(name.to_string());
        }
    }
    Err(bad_request(
        "could not determine the upstream default branch (API unreachable and no origin/HEAD)"
            .into(),
    ))
}

async fn fetch_origin(
    repo_dir: &Path,
    target: &OriginTarget,
    timeout_ms: u64,
    cap: usize,
    steps: &mut Vec<pull::PullStepView>,
) -> Result<(), ChatWorktreeError> {
    let guard = clone::AskpassGuard::new(&target.token).map_err(|e| internal(e.to_string()))?;
    let fetch = pull::run_git(
        repo_dir,
        &[
            String::from("git"),
            String::from("fetch"),
            String::from("--prune"),
            String::from("origin"),
        ],
        &guard,
        &target.token,
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    let ok = fetch.ok();
    let stderr = fetch.stderr.clone();
    steps.push(fetch.into());
    if !ok {
        return Err(bad_request(format!(
            "`git fetch origin` failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

/// The local phase of a publish, unit-testable without any network.
#[derive(Debug)]
pub(crate) struct LocalPhase {
    pub commit_sha: String,
    pub backup_ref: String,
    pub conflict: bool,
    pub conflicted_files: Vec<String>,
    pub message: String,
}

/// Squash everything the session changed since the merge-base with
/// `onto` into ONE commit (a backup ref keeps the pre-squash HEAD
/// reachable), then rebase that commit onto `onto`. The squash target
/// is the merge-base — not the stored creation commit — so re-running
/// a publish after a successful one stays idempotent. Precondition:
/// no rebase may be in progress (callers guard it); a conflict leaves
/// the rebase stopped for the chat session.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn squash_and_rebase(
    wt_dir: &Path,
    session_id: Uuid,
    onto: &str,
    message: &str,
    user_name: &str,
    user_email: &str,
    timeout_ms: u64,
    cap: usize,
    steps: &mut Vec<pull::PullStepView>,
) -> Result<LocalPhase, ChatWorktreeError> {
    let head_step = pull::run_git_local(wt_dir, &["rev-parse", "HEAD"], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    if !head_step.ok() {
        return Err(bad_request(
            "the worktree HEAD is unborn — nothing to publish".into(),
        ));
    }
    let head = head_step.stdout.trim().to_string();
    steps.push(head_step.into());

    let mb_step = pull::run_git_local(wt_dir, &["merge-base", "HEAD", onto], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    if !mb_step.ok() {
        return Err(bad_request(format!(
            "no merge-base between HEAD and {onto} — unrelated histories, nothing to publish"
        )));
    }
    let merge_base = mb_step.stdout.trim().to_string();
    steps.push(mb_step.into());

    let range = format!("{merge_base}..HEAD");
    let count_step = pull::run_git_local(wt_dir, &["rev-list", "--count", &range], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let ahead = count_step.stdout.trim().parse::<u64>().unwrap_or(u64::MAX);
    steps.push(count_step.into());
    let status_step = pull::run_git_local(wt_dir, &["status", "--porcelain"], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let dirty = status_step.ok() && !status_step.stdout.trim().is_empty();
    steps.push(status_step.into());
    if ahead == 0 && !dirty {
        return Err(bad_request(
            "nothing to publish — the worktree has no changes against the upstream base".into(),
        ));
    }

    let backup_ref = format!("refs/nagent/pre-publish/{session_id}");
    let bu_step = pull::run_git_local(wt_dir, &["update-ref", &backup_ref, &head], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let bu_ok = bu_step.ok();
    let bu_err = bu_step.stderr.clone();
    steps.push(bu_step.into());
    if !bu_ok {
        return Err(internal(format!(
            "could not record the pre-publish backup ref: {}",
            bu_err.trim()
        )));
    }

    for args in [
        vec!["reset", "--soft", merge_base.as_str()],
        vec!["add", "-A"],
    ] {
        let step = pull::run_git_local(wt_dir, &args, timeout_ms, cap)
            .await
            .map_err(|e| internal(e.to_string()))?;
        let ok = step.ok();
        let err = step.stderr.clone();
        steps.push(step.into());
        if !ok {
            return Err(bad_request(format!(
                "`git {}` failed: {}",
                args.join(" "),
                err.trim()
            )));
        }
    }

    let name_arg = format!("user.name={user_name}");
    let email_arg = format!("user.email={user_email}");
    let commit_step = pull::run_git_local(
        wt_dir,
        &["-c", &name_arg, "-c", &email_arg, "commit", "-m", message],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    let commit_ok = commit_step.ok();
    let commit_err = commit_step.stderr.clone();
    steps.push(commit_step.into());
    if !commit_ok {
        return Err(bad_request(format!(
            "`git commit` failed: {}",
            commit_err.trim()
        )));
    }
    let sha_step = pull::run_git_local(wt_dir, &["rev-parse", "HEAD"], timeout_ms, cap)
        .await
        .map_err(|e| internal(e.to_string()))?;
    let commit_sha = sha_step.stdout.trim().to_string();
    steps.push(sha_step.into());

    let rb = pull::rebase_onto(wt_dir, onto, timeout_ms, cap)
        .await
        .map_err(bad_request)?;
    let pull::RebaseOutcome {
        ok: _,
        conflict,
        conflicted_files,
        message,
        step,
    } = rb;
    steps.push(step.into());
    Ok(LocalPhase {
        commit_sha,
        backup_ref,
        conflict,
        conflicted_files,
        message,
    })
}

/// Runs only after a clean rebase; every failure is scrubbed and
/// carries the manual fallback.
#[allow(clippy::too_many_arguments)]
async fn push_and_open_pr(
    sb: &SandboxesState,
    resolved: &ResolvedWorktree,
    target: &OriginTarget,
    base_branch: &str,
    branch_override: Option<&str>,
    pr_title: &str,
    pr_body: Option<&str>,
    timeout_ms: u64,
    cap: usize,
    steps: &mut Vec<pull::PullStepView>,
) -> Result<PublishOutcome, ChatWorktreeError> {
    let mut branch = pull::current_branch(&resolved.wt).await.ok_or_else(|| {
        bad_request("the worktree HEAD is detached — check out a branch first".into())
    })?;
    if let Some(b) = branch_override.map(str::trim).filter(|s| !s.is_empty())
        && b != branch
    {
        let mv = pull::run_git_local(&resolved.wt, &["branch", "-m", b], timeout_ms, cap)
            .await
            .map_err(|e| internal(e.to_string()))?;
        let ok = mv.ok();
        let err = mv.stderr.clone();
        steps.push(mv.into());
        if !ok {
            return Err(bad_request(format!("branch rename failed: {}", err.trim())));
        }
        branch = b.to_string();
    }

    let guard = clone::AskpassGuard::new(&target.token).map_err(|e| internal(e.to_string()))?;
    let push = pull::run_git(
        &resolved.wt,
        &[
            String::from("git"),
            String::from("push"),
            String::from("-u"),
            String::from("origin"),
            branch.clone(),
        ],
        &guard,
        &target.token,
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    let push_ok = push.ok();
    let push_err = push.stderr.clone();
    steps.push(push.into());
    if !push_ok {
        return Err(bad_request(format!(
            "`git push` failed: {} — push manually from the chat session: git push -u origin {branch}",
            push_err.trim()
        )));
    }

    let body = json!({
        "title": pr_title,
        "head": branch,
        "base": base_branch,
        "body": pr_body.unwrap_or(""),
        "draft": true,
    });
    let path = format!("/repos/{}/{}/pulls", target.owner, target.repo);
    let created = sb.github.post(&target.token, &path, &body).await.map_err(|e| {
        let hint = match &e {
            nagent_github::GithubError::Upstream { status: 422, .. } => {
                " — a pull request may already exist for this branch; open it from the GitHub UI"
            }
            _ => "",
        };
        bad_request(format!("PR creation failed: {e}{hint}"))
    })?;
    let pr_url = created
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let pr_number = created.get("number").and_then(|v| v.as_u64());
    Ok(PublishOutcome {
        status: "published".into(),
        pr_url,
        pr_number,
        branch,
        base_branch: base_branch.to_string(),
        message: format!(
            "Published: draft PR {} on {}/{}",
            pr_number.map(|n| format!("#{n}")).unwrap_or_default(),
            target.owner,
            target.repo
        ),
        ..Default::default()
    })
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish` —
/// run the whole pipeline. Parks with `status = "conflict"` when the
/// rebase stops; the squash commit and the backup ref are already in
/// place at that point.
pub async fn publish(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
    req: &PublishRequest<'_>,
) -> Result<PublishOutcome, ChatWorktreeError> {
    let message = req.message.trim();
    if message.is_empty() {
        return Err(bad_request("commit message must not be empty".into()));
    }
    if message.chars().count() > MAX_COMMIT_MESSAGE_CHARS {
        return Err(bad_request(format!(
            "commit message exceeds {MAX_COMMIT_MESSAGE_CHARS} chars"
        )));
    }
    let pr_title = req
        .pr_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_pr_title(message));
    validate_pr_fields(&pr_title, req.pr_body)?;
    validate_branch_arg(req.branch)?;
    chat_worktree::validate_committer_identity(req.user_name, req.user_email)?;

    let resolved =
        chat_worktree::resolve_worktree(store, sb, user_id, session_id, expected_sandbox).await?;
    if !resolved.write {
        return Err(ChatWorktreeError::Conflict(
            "sandbox is read-only for this session".into(),
        ));
    }
    let timeout_ms = pull::DEFAULT_PULL_TIMEOUT_MS;
    let cap = pull::DEFAULT_MAX_PULL_OUTPUT_BYTES;
    let mut steps: Vec<pull::PullStepView> = Vec::new();

    if pull::rebase_in_progress(&resolved.wt, timeout_ms, cap)
        .await
        .map_err(internal)?
    {
        return Err(ChatWorktreeError::Conflict(
            "a rebase is already in progress in this worktree — resolve it in the chat session then Resume the publish, or abort it".into(),
        ));
    }

    // Fail closed before the first mutation: origin, token, upstream.
    let target = resolve_target(sb, user_id, req.account, &resolved.repo_dir).await?;
    let base_branch = default_branch(sb, &target, &resolved.repo_dir, timeout_ms, cap).await?;
    fetch_origin(&resolved.repo_dir, &target, timeout_ms, cap, &mut steps).await?;
    let onto = format!("refs/remotes/origin/{base_branch}");
    let verify = pull::run_git_local(
        &resolved.repo_dir,
        &["rev-parse", "--verify", "--quiet", &onto],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    if !verify.ok() {
        return Err(bad_request(format!(
            "the upstream branch {base_branch} does not exist on origin — nothing to rebase onto"
        )));
    }

    let phase = squash_and_rebase(
        &resolved.wt,
        session_id,
        &onto,
        message,
        req.user_name.trim(),
        req.user_email.trim(),
        timeout_ms,
        cap,
        &mut steps,
    )
    .await?;

    let mut out = PublishOutcome {
        branch: pull::current_branch(&resolved.wt).await.unwrap_or_default(),
        base_branch: base_branch.clone(),
        commit_sha: Some(phase.commit_sha.clone()),
        backup_ref: Some(phase.backup_ref.clone()),
        steps,
        ..Default::default()
    };
    if phase.conflict {
        out.status = "conflict".into();
        out.conflicted_files = phase.conflicted_files;
        out.message = format!(
            "{} Resolve the conflicts in the chat session, then Resume the publish from the diff panel. (pre-publish backup: {})",
            phase.message, phase.backup_ref
        );
        return Ok(out);
    }

    let mut tail = Vec::new();
    let published = push_and_open_pr(
        sb,
        &resolved,
        &target,
        &base_branch,
        req.branch,
        &pr_title,
        req.pr_body,
        timeout_ms,
        cap,
        &mut tail,
    )
    .await?;
    out.steps.extend(tail);
    out.status = published.status;
    out.pr_url = published.pr_url;
    out.pr_number = published.pr_number;
    out.branch = published.branch;
    out.message = published.message;
    Ok(out)
}

/// `POST /api/sandboxes/{id}/chat-worktrees/{session_id}/publish/resume` —
/// continue a parked publish. The local rebase state machine runs
/// first (all guards are offline-checkable): still-conflicted → 409;
/// stopped but resolved → `rebase --continue`; no rebase → the tree
/// must be clean and HEAD must contain the upstream tip (an aborted
/// rebase is never pushed). The network steps (origin, token, push,
/// PR) run last.
pub async fn resume(
    store: &nagent_db::Db,
    sb: &SandboxesState,
    user_id: Uuid,
    session_id: Uuid,
    expected_sandbox: Option<Uuid>,
    req: &ResumeRequest<'_>,
) -> Result<PublishOutcome, ChatWorktreeError> {
    validate_pr_fields(req.pr_title, req.pr_body)?;
    validate_branch_arg(req.branch)?;
    chat_worktree::validate_committer_identity(req.user_name, req.user_email)?;

    let resolved =
        chat_worktree::resolve_worktree(store, sb, user_id, session_id, expected_sandbox).await?;
    if !resolved.write {
        return Err(ChatWorktreeError::Conflict(
            "sandbox is read-only for this session".into(),
        ));
    }
    let timeout_ms = pull::DEFAULT_PULL_TIMEOUT_MS;
    let cap = pull::DEFAULT_MAX_PULL_OUTPUT_BYTES;
    let mut steps: Vec<pull::PullStepView> = Vec::new();

    let backup_ref = format!("refs/nagent/pre-publish/{session_id}");
    let bu = pull::run_git_local(
        &resolved.wt,
        &["rev-parse", "--verify", "--quiet", &backup_ref],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| internal(e.to_string()))?;
    if !bu.ok() {
        return Err(ChatWorktreeError::Conflict(
            "no publish is parked for this worktree — use Publish first".into(),
        ));
    }

    let in_rebase = pull::rebase_in_progress(&resolved.wt, timeout_ms, cap)
        .await
        .map_err(internal)?;
    if in_rebase {
        let unmerged = pull::unmerged_files(&resolved.wt, timeout_ms, cap)
            .await
            .map_err(internal)?;
        if !unmerged.is_empty() {
            return Err(ChatWorktreeError::Conflict(format!(
                "the rebase is still conflicted ({}) — resolve the files in the chat session first: {}",
                unmerged.len(),
                unmerged.join(", ")
            )));
        }
        let name_arg = format!("user.name={}", req.user_name.trim());
        let email_arg = format!("user.email={}", req.user_email.trim());
        let cont = pull::run_git_local(
            &resolved.wt,
            &[
                "-c",
                "core.editor=true",
                "-c",
                &name_arg,
                "-c",
                &email_arg,
                "rebase",
                "--continue",
            ],
            timeout_ms,
            cap,
        )
        .await
        .map_err(|e| internal(e.to_string()))?;
        let cont_ok = cont.ok();
        let cont_err = cont.stderr.clone();
        steps.push(cont.into());
        if !cont_ok {
            if pull::rebase_in_progress(&resolved.wt, timeout_ms, cap)
                .await
                .map_err(internal)?
            {
                let files = pull::unmerged_files(&resolved.wt, timeout_ms, cap)
                    .await
                    .map_err(internal)?;
                return Ok(PublishOutcome {
                    status: "conflict".into(),
                    conflicted_files: files,
                    backup_ref: Some(backup_ref),
                    message: "The rebase stopped again — resolve the new conflicts in the chat session, then Resume.".into(),
                    steps,
                    ..Default::default()
                });
            }
            return Err(bad_request(format!(
                "`git rebase --continue` failed: {}",
                cont_err.trim()
            )));
        }
    } else {
        let status_step =
            pull::run_git_local(&resolved.wt, &["status", "--porcelain"], timeout_ms, cap)
                .await
                .map_err(|e| internal(e.to_string()))?;
        let dirty = status_step.ok() && !status_step.stdout.trim().is_empty();
        steps.push(status_step.into());
        if dirty {
            return Err(ChatWorktreeError::Conflict(
                "the worktree has uncommitted changes — commit or stash them in the chat session, then Resume".into(),
            ));
        }
    }

    let target = resolve_target(sb, user_id, req.account, &resolved.repo_dir).await?;
    let base_branch = default_branch(sb, &target, &resolved.repo_dir, timeout_ms, cap).await?;

    if !in_rebase {
        // No rebase was in progress: the chat finished it (or aborted
        // it). Only a HEAD that contains the upstream tip may be
        // pushed — an aborted rebase must never reach the remote.
        let onto = format!("refs/remotes/origin/{base_branch}");
        let anc = pull::run_git_local(
            &resolved.wt,
            &["merge-base", "--is-ancestor", &onto, "HEAD"],
            timeout_ms,
            cap,
        )
        .await
        .map_err(|e| internal(e.to_string()))?;
        let code = anc.exit_code;
        steps.push(anc.into());
        match code {
            Some(0) => {}
            Some(1) => {
                return Err(ChatWorktreeError::Conflict(format!(
                    "HEAD does not contain origin/{base_branch} — the rebase was aborted or never finished; run Publish again"
                )));
            }
            _ => {
                return Err(bad_request(format!(
                    "cannot verify the rebase state (origin/{base_branch} is unknown locally) — run Publish again"
                )));
            }
        }
    }

    let mut out = PublishOutcome {
        base_branch: base_branch.clone(),
        backup_ref: Some(backup_ref),
        steps,
        ..Default::default()
    };
    let mut tail = Vec::new();
    let published = push_and_open_pr(
        sb,
        &resolved,
        &target,
        &base_branch,
        req.branch,
        req.pr_title.trim(),
        req.pr_body,
        timeout_ms,
        cap,
        &mut tail,
    )
    .await?;
    out.steps.extend(tail);
    out.status = published.status;
    out.pr_url = published.pr_url;
    out.pr_number = published.pr_number;
    out.branch = published.branch;
    out.message = published.message;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: u64 = 30_000;
    const CAP: usize = 64 * 1024;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .arg("-c")
            .arg("user.email=t@example.com")
            .arg("-c")
            .arg("user.name=T")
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

    fn fixture() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nagent-publish-unit-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init"]);
        std::fs::write(dir.join("file.txt"), "one\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "base"]);
        dir
    }

    #[test]
    fn default_title_takes_the_first_line_and_caps_it() {
        assert_eq!(default_pr_title("feat: x\n\nbody"), "feat: x");
        assert_eq!(default_pr_title(""), "");
        let long = "a".repeat(400);
        assert_eq!(default_pr_title(&long).chars().count(), MAX_PR_TITLE_CHARS);
    }

    #[test]
    fn pr_fields_validation() {
        assert!(validate_pr_fields("t", None).is_ok());
        assert!(validate_pr_fields("  ", None).is_err());
        let long_title = "a".repeat(MAX_PR_TITLE_CHARS + 1);
        assert!(validate_pr_fields(&long_title, None).is_err());
        let long_body = "a".repeat(MAX_PR_BODY_CHARS + 1);
        assert!(validate_pr_fields("t", Some(&long_body)).is_err());
        let ok_body = "a".repeat(MAX_PR_BODY_CHARS);
        assert!(validate_pr_fields("t", Some(&ok_body)).is_ok());
    }

    #[test]
    fn branch_arg_validation() {
        assert!(validate_branch_arg(None).is_ok());
        assert!(validate_branch_arg(Some("  ")).is_ok());
        assert!(validate_branch_arg(Some("feat/x")).is_ok());
        assert!(validate_branch_arg(Some("-bad")).is_err());
    }

    #[tokio::test]
    async fn squash_collapses_history_and_rebases_onto_upstream() {
        let dir = fixture();
        let sid = Uuid::new_v4();
        git(&dir, &["checkout", "-b", "feature"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "nagent-checkpoint: round 1"]);
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "nagent-checkpoint: round 2"]);
        let pre_squash = git(&dir, &["rev-parse", "HEAD"]);
        git(&dir, &["checkout", "main"]);
        std::fs::write(dir.join("upstream.txt"), "u\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "upstream move"]);
        git(&dir, &["checkout", "feature"]);

        let mut steps = Vec::new();
        let phase = squash_and_rebase(
            &dir, sid, "main", "feat: x", "A U Thor", "a@x", TIMEOUT, CAP, &mut steps,
        )
        .await
        .expect("the phase runs");
        assert!(!phase.conflict, "{}", phase.message);

        let log = git(&dir, &["log", "--oneline", "main..feature"]);
        assert_eq!(log.lines().count(), 1, "one squashed commit: {log}");
        assert!(log.contains("feat: x"), "{log}");
        assert!(dir.join("a.txt").exists() && dir.join("b.txt").exists());
        let anc = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["merge-base", "--is-ancestor", "main", "feature"])
            .output()
            .unwrap();
        assert!(anc.status.success(), "rebased onto the upstream tip");
        let backup = git(
            &dir,
            &["rev-parse", &format!("refs/nagent/pre-publish/{sid}")],
        );
        assert_eq!(backup, pre_squash, "backup ref keeps the pre-squash HEAD");
        let author = git(&dir, &["log", "-1", "--format=%an <%ae>"]);
        assert_eq!(author, "A U Thor <a@x>", "caller identity on the commit");

        let mut steps2 = Vec::new();
        let phase2 = squash_and_rebase(
            &dir,
            sid,
            "main",
            "feat: y",
            "A U Thor",
            "a@x",
            TIMEOUT,
            CAP,
            &mut steps2,
        )
        .await
        .expect("the re-run stays idempotent");
        assert!(!phase2.conflict);
        let log2 = git(&dir, &["log", "--oneline", "main..feature"]);
        assert_eq!(log2.lines().count(), 1, "still one commit: {log2}");
        assert!(log2.contains("feat: y"), "{log2}");
    }

    #[tokio::test]
    async fn conflict_parks_the_rebase_for_the_chat() {
        let dir = fixture();
        let sid = Uuid::new_v4();
        git(&dir, &["checkout", "-b", "feature"]);
        std::fs::write(dir.join("file.txt"), "one\nTWO-agent\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "agent line"]);
        git(&dir, &["checkout", "main"]);
        std::fs::write(dir.join("file.txt"), "one\nTWO-upstream\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "upstream line"]);
        git(&dir, &["checkout", "feature"]);

        let mut steps = Vec::new();
        let phase = squash_and_rebase(
            &dir, sid, "main", "feat: x", "A", "a@x", TIMEOUT, CAP, &mut steps,
        )
        .await
        .expect("the phase returns the parked state");
        assert!(phase.conflict, "{}", phase.message);
        assert_eq!(phase.conflicted_files, vec!["file.txt".to_string()]);
        let st = git(&dir, &["status"]);
        assert!(st.contains("rebase in progress"), "{st}");

        std::fs::write(dir.join("file.txt"), "one\nTWO-merged\n").unwrap();
        git(&dir, &["add", "file.txt"]);
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .arg("-c")
            .arg("user.email=a@x")
            .arg("-c")
            .arg("user.name=A")
            .arg("-c")
            .arg("core.editor=true")
            .args(["rebase", "--continue"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "continue: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let log = git(&dir, &["log", "--oneline", "main..feature"]);
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(
            git(&dir, &["status"]).contains("working tree clean"),
            "clean after the chat resolved"
        );
    }

    #[tokio::test]
    async fn nothing_to_publish_is_refused() {
        let dir = fixture();
        let sid = Uuid::new_v4();
        let mut steps = Vec::new();
        match squash_and_rebase(
            &dir, sid, "main", "feat: x", "A", "a@x", TIMEOUT, CAP, &mut steps,
        )
        .await
        {
            Err(ChatWorktreeError::BadRequest(m)) => {
                assert!(m.contains("nothing to publish"), "{m}")
            }
            other => panic!("expected BadRequest, got {other:?}"),
        }
    }
}
