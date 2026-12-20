//! `github_review_pr` — fetch a PR's detail, unified diff, and
//! changed files in one call, then return a structured review
//! dataset plus a `review_prompt` for the LLM to fill in (HL12).
//!
//! Read-only: the three endpoints are the same ones
//! `github_get_pr` / `github_get_pr_diff` / `github_get_pr_files`
//! expose individually — bundling them lets a review round cost one
//! tool call (and one cache entry per endpoint) instead of three.
//! The diff and per-file patches are capped by
//! `[agents.github].max_diff_bytes` / `max_patch_bytes` exactly like
//! the standalone agents.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::{GithubClient, truncate};
use super::{
    account_prop, cap_text, confirm_reason_for, login_of, parse_account_arg, parse_number,
    parse_repo, resolve_repo_account, run, run_text,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct ReviewPrAgent {
    client: GithubClient,
}

impl ReviewPrAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    ReviewPrAgent,
    "github_review_pr",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(ReviewPrAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ReviewPrAgent {
    fn name(&self) -> &str {
        "github_review_pr"
    }

    fn description(&self) -> &str {
        "Fetch a GitHub PR's detail, unified diff, and changed files in \
         one call, then return a structured dataset plus a review prompt \
         for the LLM to fill in: summary, per-file concerns with \
         severity, and actionable suggestions. Args: `repo` \
         (`\"owner/repo\"`), `number`, `account?` (a name from \
         `github_list_accounts` or `\"default\"`; omit to auto-resolve \
         the account that can read the repo). Read-only; the diff and \
         per-file patches are capped by `[agents.github]`."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\"owner/repo\"`.",
                },
                "number": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Pull request number.",
                },
                "account": account_prop(false),
            },
            "required": ["repo", "number"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github",
            "pull request",
            "pr",
            "review",
            "code review",
            "critique",
            "feedback",
        ]
    }

    fn requires_confirmation(
        &self,
        _ctx: &UserContext,
        args: &Value,
    ) -> crate::agents::ConfirmationDecision {
        confirm_reason_for(self.name(), parse_account_arg(args).as_deref())
    }

    fn untrusted_output(&self) -> bool {
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let (owner, repo) = parse_repo(&args)?;
        let full = format!("{owner}/{repo}");
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let account_name = account.name.clone();
        let number = parse_number(&args)?;

        // 1. PR detail (JSON, cached like `github_get_pr`).
        let detail_path = format!("/repos/{owner}/{repo}/pulls/{number}");
        let detail = run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (detail_path.as_str(), Vec::new()),
            move |raw, cfg| {
                json!({
                    "ok": true,
                    "data": {
                        "title": raw.get("title"),
                        "body": cap_text(&raw.get("body").cloned().unwrap_or(Value::Null), cfg.max_body_bytes),
                        "state": raw.get("state"),
                        "user": login_of(raw),
                        "draft": raw.get("draft"),
                        "additions": raw.get("additions"),
                        "deletions": raw.get("deletions"),
                        "changed_files": raw.get("changed_files"),
                        "html_url": raw.get("html_url"),
                    }
                })
            },
        )
        .await?;

        // 2. Unified diff (text via the diff Accept header, capped
        // like `github_get_pr_diff`).
        let diff = run_text(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (detail_path.as_str(), Vec::new(), nagent_github::ACCEPT_DIFF),
            move |text, cfg| {
                json!({
                    "ok": true,
                    "data": {
                        "truncated": text.len() > cfg.max_diff_bytes,
                        "diff": truncate(text, cfg.max_diff_bytes),
                    }
                })
            },
        )
        .await?;

        // 3. Changed files (JSON, per-file patches capped like
        // `github_get_pr_files`; the first 50 files keep the payload
        // bounded on large PRs).
        let files_path = format!("/repos/{owner}/{repo}/pulls/{number}/files");
        let files = run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (files_path.as_str(), Vec::new()),
            move |raw, cfg| {
                let items = raw
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .take(50)
                            .map(|f| {
                                json!({
                                    "filename": f.get("filename"),
                                    "status": f.get("status"),
                                    "additions": f.get("additions"),
                                    "deletions": f.get("deletions"),
                                    "patch": cap_text(&f.get("patch").cloned().unwrap_or(Value::Null), cfg.max_patch_bytes),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                json!({ "ok": true, "data": { "files": items } })
            },
        )
        .await?;

        // Combine the three encoded payloads into the review dataset.
        // Re-parsing is cheap (they are small, cached strings) and
        // keeps each endpoint's cache entry in its own shape.
        let detail_data = decode_data(&detail)?;
        let diff_data = decode_data(&diff)?;
        let files_data = decode_data(&files)?;
        let title = detail_data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let body = detail_data
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("");
        let additions = detail_data
            .get("additions")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let deletions = detail_data
            .get("deletions")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let changed_files = detail_data
            .get("changed_files")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let diff_text = diff_data.get("diff").and_then(Value::as_str).unwrap_or("");

        let result = json!({
            "ok": true,
            "data": {
                "account": account_name,
                "repo": full,
                "number": number,
                "pr": detail_data,
                "diff": diff_data,
                "files": files_data,
                "review_prompt": format!(
                    "You are reviewing PR #{number} in {full}. \
                     Title: {title}. \
                     Description: {body}. \
                     Changes: +{additions} -{deletions} across {changed_files} files. \
                     \n\nDiff:\n```diff\n{diff_text}\n```\n\n\
                     Produce a structured review with:\n\
                     1. **Summary** — 2-3 sentences on what this PR does\n\
                     2. **Concerns** — list issues grouped by file, with severity (high/medium/low)\n\
                     3. **Suggestions** — actionable improvements\n\
                     Be specific. Reference file names and line numbers from the diff.",
                ),
            }
        });

        Ok(result.to_string())
    }
}

/// Unwrap one encoded `{ok, data}` payload back into its `data`
/// value. The payloads come from [`run`] / [`run_text`] in this
/// module, so a parse failure here is an internal encoding bug, not
/// an upstream condition.
fn decode_data(encoded: &str) -> Result<Value, AgentError> {
    serde_json::from_str::<Value>(encoded)
        .ok()
        .map(|v| v.get("data").cloned().unwrap_or(Value::Null))
        .ok_or_else(|| AgentError::AgentFailed("github review: payload did not decode".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_stable() {
        let agent = ReviewPrAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_review_pr");
    }

    #[test]
    fn descriptor_id_and_feature() {
        assert_eq!(ReviewPrAgent::DESCRIPTOR.id, "github_review_pr");
        assert_eq!(ReviewPrAgent::DESCRIPTOR.feature, "github-agent");
        // The agent's output is LLM-generated PR content — the tool
        // loop must treat it as untrusted (AGENTS.md §6 posture).
        const { assert!(ReviewPrAgent::DESCRIPTOR.untrusted_output) };
    }

    #[test]
    fn decode_data_extracts_the_data_envelope() {
        let encoded = r#"{"ok":true,"data":{"title":"t","additions":3}}"#;
        let data = decode_data(encoded).unwrap();
        assert_eq!(data.get("title").and_then(Value::as_str), Some("t"));
        assert_eq!(data.get("additions").and_then(Value::as_i64), Some(3));
    }

    #[test]
    fn decode_data_rejects_garbage() {
        assert!(decode_data("not json").is_err());
    }
}
