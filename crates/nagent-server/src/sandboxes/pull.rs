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
async fn run_git(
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
