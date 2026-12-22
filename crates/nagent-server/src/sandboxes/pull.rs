//! "Pull to a clean state" for one cloned repo of a sandbox.
//!
//! Resets a repo to match its remote branch, discarding local work.
//! The sequence is `fetch` → `checkout --force <branch>` (creating it
//! from the remote when absent) → `reset --hard` → `clean -fd`, i.e.
//! the worktree and index end up exactly at the fetched commit and
//! untracked files are removed. This is destructive by design, which
//! is why the UI asks for explicit confirmation first.
//!
//! Security posture is the clone's (`clone.rs`): the remote URL is
//! read from the repo config and restricted to `https://` / `http://`
//! without embedded credentials, the token rides `GIT_ASKPASS` in a
//! `0700` temp dir (never argv / env / logs), the child environment is
//! scrubbed, and both streams are scrubbed of the token and capped.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use secrecy::SecretString;
use tokio::io::AsyncReadExt;

use super::clone::{self, AskpassGuard, TokenError};
use super::{SandboxError, SandboxesState};

/// Per-command timeout for one git step of a pull.
pub const DEFAULT_PULL_TIMEOUT_MS: u64 = 120_000;
/// Cap on captured stdout / stderr of one git step.
pub const DEFAULT_MAX_PULL_OUTPUT_BYTES: usize = 64 * 1024;

/// One captured git step.
#[derive(Debug, Default)]
pub struct PullStep {
    pub argv: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl PullStep {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }
}

/// Result of a full clean pull.
#[derive(Debug, Default, serde::Serialize)]
pub struct PullOutcome {
    pub branch: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub duration_ms: u128,
    pub steps: Vec<PullStepView>,
}

/// Serializable view of a step (no token ever lands here).
#[derive(Debug, Default, serde::Serialize)]
pub struct PullStepView {
    pub argv: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub ok: bool,
}

impl From<PullStep> for PullStepView {
    fn from(s: PullStep) -> Self {
        Self {
            ok: s.ok(),
            argv: s.argv,
            exit_code: s.exit_code,
            stdout: s.stdout,
            stderr: s.stderr,
            timed_out: s.timed_out,
        }
    }
}

fn read_capped_bytes(buf: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    if buf.len() < cap {
        let room = cap - buf.len();
        buf.extend_from_slice(&chunk[..room.min(chunk.len())]);
    }
}

/// Run one git command in `cwd` with the clone's scrubbed env +
/// askpass wiring. `argv[0]` must be `git`.
pub(crate) async fn run_git(
    cwd: &Path,
    argv: &[String],
    guard: &AskpassGuard,
    token: &SecretString,
    timeout_ms: u64,
    cap: usize,
) -> Result<PullStep, SandboxError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    for (k, v) in clone::clone_child_env(guard) {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| SandboxError::Io(format!("cannot spawn `git`: {e}")))?;
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    let read = async {
        let mut ob = Vec::new();
        let mut eb = Vec::new();
        let mut ochunk = [0u8; 8192];
        let mut echunk = [0u8; 8192];
        loop {
            tokio::select! {
                n = out.read(&mut ochunk) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read_capped_bytes(&mut ob, &ochunk[..n], cap),
                },
                n = err.read(&mut echunk) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read_capped_bytes(&mut eb, &echunk[..n], cap),
                },
            }
        }
        (ob, eb)
    };
    let waited = tokio::time::timeout(Duration::from_millis(timeout_ms.max(1)), async {
        let (ob, eb) = read.await;
        let status = child.wait().await;
        (ob, eb, status)
    })
    .await;
    let (ob, eb, code, timed_out) = match waited {
        Ok((ob, eb, status)) => {
            let code = status
                .map_err(|e| SandboxError::Io(format!("wait: {e}")))?
                .code();
            (ob, eb, code, false)
        }
        Err(_) => {
            let _ = child.kill().await;
            (Vec::new(), Vec::new(), None, true)
        }
    };
    Ok(PullStep {
        argv: argv.join(" "),
        exit_code: code,
        stdout: clone::scrub_token(&String::from_utf8_lossy(&ob), token),
        stderr: clone::scrub_token(&String::from_utf8_lossy(&eb), token),
        timed_out,
    })
}

/// Run a credential-free git command in `cwd` with the scrubbed env
/// (no askpass, no token to scrub) — used by the worktree sync for the
/// local-only steps (`status`, `rebase`, `rev-parse`) and by the
/// publish pipeline.
pub(crate) async fn run_git_local(
    cwd: &Path,
    argv: &[&str],
    timeout_ms: u64,
    cap: usize,
) -> Result<PullStep, SandboxError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(argv)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        cmd.env("HOME", home);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| SandboxError::Io(format!("cannot spawn `git`: {e}")))?;
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    let read = async {
        let mut ob = Vec::new();
        let mut eb = Vec::new();
        let mut ochunk = [0u8; 8192];
        let mut echunk = [0u8; 8192];
        loop {
            tokio::select! {
                n = out.read(&mut ochunk) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read_capped_bytes(&mut ob, &ochunk[..n], cap),
                },
                n = err.read(&mut echunk) => match n {
                    Ok(0) | Err(_) => break,
                    Ok(n) => read_capped_bytes(&mut eb, &echunk[..n], cap),
                },
            }
        }
        (ob, eb)
    };
    let waited = tokio::time::timeout(Duration::from_millis(timeout_ms.max(1)), async {
        let (ob, eb) = read.await;
        let status = child.wait().await;
        (ob, eb, status)
    })
    .await;
    let (ob, eb, code, timed_out) = match waited {
        Ok((ob, eb, status)) => {
            let code = status
                .map_err(|e| SandboxError::Io(format!("wait: {e}")))?
                .code();
            (ob, eb, code, false)
        }
        Err(_) => {
            let _ = child.kill().await;
            (Vec::new(), Vec::new(), None, true)
        }
    };
    Ok(PullStep {
        argv: format!("git {}", argv.join(" ")),
        exit_code: code,
        stdout: String::from_utf8_lossy(&ob).into_owned(),
        stderr: String::from_utf8_lossy(&eb).into_owned(),
        timed_out,
    })
}

/// Read `remote.origin.url` of a repo; `None` when unset.
pub async fn origin_url(repo_dir: &Path) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .args(["config", "--get", "remote.origin.url"])
        .current_dir(repo_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("HOME", std::env::var_os("HOME")?)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Only `https://` / `http://` remotes without embedded credentials
/// are pullable — same rule as `local_exec`'s remote-operand policy,
/// so a repo whose origin is a local path or `file://` URL cannot be
/// used to read outside the sandbox.
pub fn validate_origin(url: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|_| {
        "remote origin is not an https:// or http:// URL — re-clone it through the Sandboxes tab"
            .to_string()
    })?;
    if !matches!(u.scheme(), "https" | "http") {
        return Err(format!(
            "remote origin scheme `{}` is refused — only https:// or http:// is pullable",
            u.scheme()
        ));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(
            "remote origin embeds credentials (user:pass@host) — remove them and re-clone".into(),
        );
    }
    Ok(())
}

/// The current branch of a repo (`rev-parse --abbrev-ref HEAD`);
/// `None` on a detached HEAD or an empty repo.
pub async fn current_branch(repo_dir: &Path) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("HOME", std::env::var_os("HOME")?)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty() && s != "HEAD").then_some(s)
}

/// Short HEAD sha; `None` when the repo has no commit yet.
pub async fn head_sha(repo_dir: &Path) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(repo_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("HOME", std::env::var_os("HOME")?)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Fetch + hard-reset one repo onto its remote branch, dropping
/// tracked modifications, staged changes and untracked files.
///
/// `branch` defaults to the repo's current branch. Returns the step
/// log so the UI can show what git said on failure.
pub async fn pull_clean(
    state: &SandboxesState,
    user_id: uuid::Uuid,
    account: Option<&str>,
    repo_dir: &Path,
    branch: Option<&str>,
    timeout_ms: u64,
    cap: usize,
) -> Result<PullOutcome, String> {
    let Some(url) = origin_url(repo_dir).await else {
        return Err("repo has no `remote.origin.url` — nowhere to pull from".into());
    };
    validate_origin(&url)?;
    let target = match branch {
        Some(b) => {
            clone::validate_branch(b)?;
            b.to_string()
        }
        None => current_branch(repo_dir)
            .await
            .ok_or_else(|| "HEAD is detached — pick a branch to pull".to_string())?,
    };
    let (_account_name, token) = clone::resolve_github_token(state, user_id, account)
        .await
        .map_err(|e| match e {
            TokenError::NotConfigured => {
                "no GitHub account configured — add one in Settings → Integrations (github)".into()
            }
            TokenError::UnknownAccount(n) => format!("unknown GitHub account `{n}`"),
            TokenError::Vault(m) => format!("the saved github.accounts blob is invalid: {m}"),
        })?;
    let guard = AskpassGuard::new(&token).map_err(|e| e.to_string())?;

    let started = Instant::now();
    let before = head_sha(repo_dir).await;
    let mut steps: Vec<PullStep> = Vec::new();

    macro_rules! git_step {
        ($($arg:expr),+ $(,)?) => {
            run_git(
                repo_dir,
                &[String::from("git"), $($arg.to_string()),+],
                &guard,
                &token,
                timeout_ms,
                cap,
            )
            .await
            .map_err(|e| e.to_string())?
        };
    }

    let fetch = git_step!("fetch", "--prune", "origin");
    if !fetch.ok() {
        steps.push(fetch);
        return Ok(finish(Some(target), before, None, started, steps));
    }
    steps.push(fetch);

    let remote_ref = format!("refs/remotes/origin/{target}");
    let has_remote = git_step!("rev-parse", "--verify", "--quiet", &remote_ref);
    if !has_remote.ok() {
        return Err(format!(
            "branch `{target}` does not exist on the remote (`{url}`)"
        ));
    }

    let checkout = git_step!("checkout", "--force", &target);
    let ok = checkout.ok();
    steps.push(checkout);
    if !ok {
        let create = git_step!("checkout", "--force", "-B", &target, &remote_ref);
        let ok = create.ok();
        steps.push(create);
        if !ok {
            return Ok(finish(Some(target), before, None, started, steps));
        }
    }

    let reset = git_step!("reset", "--hard", &remote_ref);
    let ok = reset.ok();
    steps.push(reset);
    if !ok {
        return Ok(finish(Some(target), before, None, started, steps));
    }

    let clean = git_step!("clean", "-fd");
    steps.push(clean);

    let after = head_sha(repo_dir).await;
    Ok(finish(Some(target), before, after, started, steps))
}

fn finish(
    branch: Option<String>,
    before: Option<String>,
    after: Option<String>,
    started: Instant,
    steps: Vec<PullStep>,
) -> PullOutcome {
    PullOutcome {
        branch: branch.unwrap_or_default(),
        before,
        after,
        duration_ms: started.elapsed().as_millis(),
        steps: steps.into_iter().map(PullStepView::from).collect(),
    }
}

/// Result of a chat-worktree sync (fetch + rebase), serialised for
/// the Sandboxes tab. `ok` drives the UI; on `conflict` the rebase is
/// left **stopped in the conflicted state** on purpose — the chat
/// session resolves it there (`rebase` is in `git_write_verbs`, so the
/// agent can `git rebase --continue` / `--abort` through `local_exec`).
#[derive(Debug, Default, serde::Serialize)]
pub struct SyncOutcome {
    pub ok: bool,
    pub conflict: bool,
    /// Whether `fetch origin` actually ran (false when the clone has
    /// no usable origin — the rebase then targets the clone HEAD).
    pub fetched: bool,
    /// The clone's current branch (the upstream context).
    pub branch: String,
    /// The ref the worktree was rebased onto.
    pub onto: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub conflicted_files: Vec<String>,
    pub message: String,
    pub steps: Vec<PullStepView>,
}

/// Fetch the clone's origin and rebase a linked worktree's branch onto
/// the fresh upstream (the remote branch of the clone's current
/// branch when the fetch yields one, else the clone HEAD).
///
/// Refuses — without touching anything — when the worktree carries
/// uncommitted tracked changes (git would refuse anyway; the message
/// tells the user to commit or stash them through the chat session).
/// On a rebase conflict the stopped state is **kept** so the chat
/// session can fix it; the conflicted file list is reported. Local
/// verbs only; the branch is never pushed; credentials ride the
/// clone's askpass posture and are scrubbed from every captured
/// stream (same rules as [`pull_clean`]).
pub async fn sync_worktree(
    state: &SandboxesState,
    user_id: uuid::Uuid,
    account: Option<&str>,
    repo_dir: &Path,
    wt_dir: &Path,
    timeout_ms: u64,
    cap: usize,
) -> Result<SyncOutcome, String> {
    let mut out = SyncOutcome::default();

    let branch = current_branch(repo_dir)
        .await
        .ok_or_else(|| "the clone's HEAD is detached — check out a branch first".to_string())?;
    out.branch = branch.clone();

    // Uncommitted tracked changes would make git refuse the rebase;
    // refuse early with an actionable message instead.
    let dirty = run_git_local(
        wt_dir,
        &["status", "--porcelain", "--untracked-files=no"],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| e.to_string())?;
    if dirty.ok() && !dirty.stdout.trim().is_empty() {
        let files: Vec<&str> = dirty
            .stdout
            .lines()
            .map(|l| l[3..].trim())
            .filter(|f| !f.is_empty())
            .take(8)
            .collect();
        return Err(format!(
            "the worktree has uncommitted changes ({}{}) — commit or stash them in the chat session first",
            files.join(", "),
            if dirty.stdout.lines().count() > files.len() {
                "…"
            } else {
                ""
            }
        ));
    }

    out.before = head_sha(wt_dir).await;

    // Fetch when the clone has a pullable origin; a missing or broken
    // origin is not fatal — the rebase then targets the clone HEAD.
    let mut fetched = false;
    if let Some(url) = origin_url(repo_dir).await
        && validate_origin(&url).is_ok()
    {
        let (_account_name, token) = clone::resolve_github_token(state, user_id, account)
            .await
            .map_err(|e| match e {
                TokenError::NotConfigured => {
                    "no GitHub account configured — add one in Settings → Integrations (github)"
                        .into()
                }
                TokenError::UnknownAccount(n) => format!("unknown GitHub account `{n}`"),
                TokenError::Vault(m) => format!("the saved github.accounts blob is invalid: {m}"),
            })?;
        let guard = AskpassGuard::new(&token).map_err(|e| e.to_string())?;
        let fetch = run_git(
            repo_dir,
            &[
                String::from("git"),
                "fetch".into(),
                "--prune".into(),
                "origin".into(),
            ],
            &guard,
            &token,
            timeout_ms,
            cap,
        )
        .await
        .map_err(|e| e.to_string())?;
        let fetch_ok = fetch.ok();
        let fetch_stderr = fetch.stderr.clone();
        out.steps.push(fetch.into());
        if !fetch_ok {
            return Err(format!(
                "`git fetch origin` failed: {}",
                fetch_stderr.trim()
            ));
        }
        fetched = true;
    }

    // Rebase target: the fresh remote branch when it exists, else the
    // clone HEAD.
    let remote_ref = format!("refs/remotes/origin/{branch}");
    let has_remote: Option<bool> = if fetched {
        Some(
            run_git_local(
                repo_dir,
                &["rev-parse", "--verify", "--quiet", &remote_ref],
                timeout_ms,
                cap,
            )
            .await
            .map_err(|e| e.to_string())?
            .ok(),
        )
    } else {
        None
    };
    let (onto, onto_label) = match has_remote {
        Some(true) => (remote_ref.clone(), format!("origin/{branch}")),
        _ => {
            let head = head_sha(repo_dir)
                .await
                .ok_or_else(|| "the clone has no commit to rebase onto".to_string())?;
            (head.clone(), head)
        }
    };
    out.onto = onto_label.clone();
    out.fetched = fetched;

    let rb = rebase_onto(wt_dir, &onto, timeout_ms, cap).await?;
    out.steps.push(rb.step.into());
    if rb.ok {
        out.ok = true;
        out.after = head_sha(wt_dir).await;
        out.message = format!("Rebased onto {onto_label}.");
        return Ok(out);
    }
    out.conflict = true;
    out.conflicted_files = rb.conflicted_files;
    out.message = rb.message;
    Ok(out)
}

pub(crate) async fn rebase_in_progress(
    wt_dir: &Path,
    timeout_ms: u64,
    cap: usize,
) -> Result<bool, String> {
    let git_path = run_git_local(
        wt_dir,
        &["rev-parse", "--git-path", "rebase-merge"],
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(match git_path.exit_code {
        Some(0) => {
            let p = git_path.stdout.trim();
            if p.is_empty() {
                false
            } else {
                let candidate = std::path::Path::new(p);
                // `--git-path` answers a cwd-relative path for plain
                // repos and an absolute one for linked worktrees —
                // resolve both against `wt_dir`, never the process cwd.
                let resolved = if candidate.is_absolute() {
                    candidate.to_path_buf()
                } else {
                    wt_dir.join(candidate)
                };
                resolved.exists()
            }
        }
        _ => false,
    })
}

/// Unmerged paths from `status --porcelain` (XY where X or Y is `U`) —
/// more reliable across git versions than the diff `--diff-filter=U`
/// filter during an in-progress rebase.
pub(crate) async fn unmerged_files(
    wt_dir: &Path,
    timeout_ms: u64,
    cap: usize,
) -> Result<Vec<String>, String> {
    let status = run_git_local(wt_dir, &["status", "--porcelain"], timeout_ms, cap)
        .await
        .map_err(|e| e.to_string())?;
    Ok(status
        .stdout
        .lines()
        .filter_map(|l| {
            let xy = l.get(..2)?;
            if xy.contains('U') {
                Some(l.get(3..).unwrap_or("").trim().to_string())
            } else {
                None
            }
        })
        .collect())
}

pub(crate) struct RebaseOutcome {
    pub ok: bool,
    pub conflict: bool,
    pub conflicted_files: Vec<String>,
    pub message: String,
    pub step: PullStep,
}

/// Rebase the worktree HEAD onto `onto`. On a conflict the stopped
/// state is **kept** so the chat session can fix it and the conflicted
/// files are reported; any other failure is an `Err` carrying the
/// scrubbed stderr.
pub(crate) async fn rebase_onto(
    wt_dir: &Path,
    onto: &str,
    timeout_ms: u64,
    cap: usize,
) -> Result<RebaseOutcome, String> {
    let rebase = run_git_local(
        wt_dir,
        &crate::sandboxes::checkpoints::identity_args_with(&["rebase", onto]),
        timeout_ms,
        cap,
    )
    .await
    .map_err(|e| e.to_string())?;
    if rebase.ok() {
        return Ok(RebaseOutcome {
            ok: true,
            conflict: false,
            conflicted_files: Vec::new(),
            message: format!("Rebased onto {onto}."),
            step: rebase,
        });
    }
    let rebase_stderr = rebase.stderr.clone();
    if rebase_in_progress(wt_dir, timeout_ms, cap).await? {
        let conflicted_files = unmerged_files(wt_dir, timeout_ms, cap).await?;
        let message = format!(
            "Rebase stopped on a conflict ({} file(s)) — resolve it in the chat session (`git rebase --continue` / `--abort` are allowed there), or abort the rebase to get back.",
            conflicted_files.len()
        );
        return Ok(RebaseOutcome {
            ok: false,
            conflict: true,
            conflicted_files,
            message,
            step: rebase,
        });
    }
    Err(format!("`git rebase` failed: {}", rebase_stderr.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_policy_refuses_credentials_and_non_http() {
        for ok in [
            "https://github.com/org/repo.git",
            "http://example.com/r.git",
        ] {
            assert!(validate_origin(ok).is_ok(), "expected acceptance for {ok}");
        }
        for bad in [
            "https://user:pass@github.com/org/repo.git",
            "https://user@github.com/org/repo.git",
            "git@github.com:org/repo.git",
            "file:///etc/passwd",
            "/srv/repo",
            "ssh://git@host/r.git",
            "not a url",
        ] {
            assert!(validate_origin(bad).is_err(), "expected refusal for {bad}");
        }
    }

    #[test]
    fn origin_error_never_echoes_the_credential() {
        let err = validate_origin("https://user:ghp_secret@github.com/o/r.git").unwrap_err();
        assert!(
            !err.contains("ghp_secret"),
            "credential leaked in error: {err}"
        );
    }

    #[test]
    fn step_view_reports_ok_only_on_zero_exit() {
        let ok = PullStepView::from(PullStep {
            argv: "git fetch".into(),
            exit_code: Some(0),
            ..Default::default()
        });
        assert!(ok.ok);
        let fail = PullStepView::from(PullStep {
            argv: "git fetch".into(),
            exit_code: Some(1),
            ..Default::default()
        });
        assert!(!fail.ok);
        let timed = PullStepView::from(PullStep {
            argv: "git fetch".into(),
            exit_code: Some(0),
            timed_out: true,
            ..Default::default()
        });
        assert!(!timed.ok);
    }
}
