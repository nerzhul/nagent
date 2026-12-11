//! Read-only CI pass-through for sandbox repos and runs (plan
//! 1797854580000 phase 4, H4 user-CI gate).
//!
//! Pure proxy to the GitHub API at request time: **no CI state is
//! stored in our DB** — the only caching is the existing SHA-keyed
//! GitHub response cache (`ci_status`), which is immutable per head
//! SHA, so a cached entry can never go stale. The caller's vault
//! token is resolved server-side and never leaves the process nor
//! appears in a response (AGENTS.md §6); job-log excerpts are capped
//! and token-scrubbed.

use std::path::Path;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::error::AuthError;

use super::{SandboxesState, clone, worktree};

pub const MAX_CI_JOBS: usize = 50;
pub const MAX_CI_LOG_EXCERPT: usize = 4096;

/// `owner/repo` out of a git remote URL, restricted to the configured
/// clone hosts (same parser as the clone route).
fn repo_full_name_from_remote(sb: &SandboxesState, remote: &str) -> Result<String, AuthError> {
    let spec =
        clone::parse_repo_spec(remote, &sb.cfg.git.clone_hosts).map_err(AuthError::BadRequest)?;
    Ok(format!("{}/{}", spec.owner, spec.repo))
}

fn validate_sha(sha: &str) -> Result<(), AuthError> {
    let ok =
        (7..=64).contains(&sha.len()) && sha.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(AuthError::BadRequest("sha must be 7..=64 hex chars".into()))
    }
}

fn token_err(e: clone::TokenError) -> AuthError {
    match e {
        clone::TokenError::NotConfigured => AuthError::BadRequest(
            "no GitHub account configured — add one in Settings → Integrations (github)".into(),
        ),
        clone::TokenError::UnknownAccount(n) => {
            AuthError::BadRequest(format!("unknown GitHub account `{n}`"))
        }
        clone::TokenError::Vault(m) => {
            AuthError::BadRequest(format!("the saved github.accounts blob is invalid: {m}"))
        }
    }
}

fn cap_excerpt(s: &str, token: &secrecy::SecretString) -> String {
    let scrubbed = clone::scrub_token(s, token);
    let mut out: String = scrubbed.chars().take(MAX_CI_LOG_EXCERPT).collect();
    if scrubbed.len() > MAX_CI_LOG_EXCERPT {
        out.push_str("\n…[truncated]");
    }
    out
}

/// CI summary for one repo/worktree directory: aggregated
/// conclusion from check-runs (+ commit statuses), plus the workflow
/// run's jobs with capped, scrubbed log excerpts for failed jobs.
/// `sha` defaults to the directory's `HEAD`.
pub async fn ci_for_repo_dir(
    sb: &SandboxesState,
    user_id: Uuid,
    repo_dir: &Path,
    sha: Option<&str>,
    refresh: bool,
) -> Result<Value, AuthError> {
    let (account, token) = clone::resolve_github_token(sb, user_id, None)
        .await
        .map_err(token_err)?;
    let remote = worktree::git_wt(repo_dir, &["config", "--get", "remote.origin.url"])
        .await
        .map_err(|_| AuthError::BadRequest("repo has no origin remote".into()))?;
    let full = repo_full_name_from_remote(sb, remote.trim())?;
    let sha = match sha.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            validate_sha(s)?;
            s.to_string()
        }
        None => worktree::git_wt(repo_dir, &["rev-parse", "HEAD"])
            .await
            .map_err(|_| AuthError::BadRequest("cannot resolve HEAD".into()))?
            .trim()
            .to_string(),
    };
    let status = match nagent_github::client::ci_status(
        &sb.github, &token, user_id, &account, &full, &sha, refresh,
    )
    .await
    {
        Ok(v) => v,
        Err(nagent_github::GithubError::Upstream { status: 404, .. }) => {
            json!({ "state": "unknown", "detail": "no access to CI status" })
        }
        Err(e) => return Err(AuthError::BadGateway(e.to_string())),
    };
    let conclusion = status
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let detail = status
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let Some((owner, name)) = full.split_once('/') else {
        return Err(AuthError::BadRequest(format!("invalid repo `{full}`")));
    };
    let mut url = format!("https://github.com/{full}/actions");
    let mut jobs: Vec<Value> = Vec::new();
    let runs = sb
        .github
        .get(
            &token,
            &format!("/repos/{owner}/{name}/actions/runs"),
            &[
                ("head_sha".to_string(), sha.clone()),
                ("per_page".to_string(), "10".to_string()),
            ],
        )
        .await;
    if let Ok(payload) = runs
        && let Some(run0) = payload
            .get("workflow_runs")
            .and_then(|r| r.as_array())
            .and_then(|a| a.first())
    {
        if let Some(u) = run0.get("html_url").and_then(|v| v.as_str()) {
            url = u.to_string();
        }
        if let Some(run_id) = run0.get("id").and_then(|v| v.as_i64()) {
            let jobs_payload = sb
                .github
                .get(
                    &token,
                    &format!("/repos/{owner}/{name}/actions/runs/{run_id}/jobs"),
                    &[("per_page".to_string(), "100".to_string())],
                )
                .await;
            if let Ok(jp) = jobs_payload
                && let Some(arr) = jp.get("jobs").and_then(|j| j.as_array())
            {
                for job in arr.iter().take(MAX_CI_JOBS) {
                    let jname = job
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    let jconcl = job
                        .get("conclusion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending")
                        .to_string();
                    let jurl = job
                        .get("html_url")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let mut log_excerpt: Option<String> = None;
                    if jconcl == "failure"
                        && let Some(job_id) = job.get("id").and_then(|v| v.as_i64())
                        && let Ok(text) = sb
                            .github
                            .get_text_with_accept(
                                &token,
                                &format!("/repos/{owner}/{name}/actions/jobs/{job_id}/logs"),
                                &[],
                                nagent_github::client::ACCEPT_JSON,
                            )
                            .await
                    {
                        log_excerpt = Some(cap_excerpt(&text, &token));
                    }
                    jobs.push(json!({
                        "name": jname,
                        "conclusion": jconcl,
                        "url": jurl,
                        "log_excerpt": log_excerpt,
                    }));
                }
            }
        }
    }
    Ok(json!({
        "repo": full,
        "sha": sha,
        "conclusion": conclusion,
        "detail": detail,
        "url": url,
        "jobs": jobs,
    }))
}
