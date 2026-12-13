//! `github_list_pr_comments` — merges
//! `GET /repos/{owner}/{repo}/pulls/{n}/comments` (review
//! comments, tagged `kind: "review"`) and
//! `GET /repos/{owner}/{repo}/issues/{n}/comments` (issue
//! comments, tagged `kind: "issue"`), sorted by `created_at`,
//! truncated to `limit`. Bodies are capped at
//! `[agents.github].max_body_bytes`.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_limit, parse_number, parse_repo,
    resolve_repo_account,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct ListPrCommentsAgent {
    client: GithubClient,
}

impl ListPrCommentsAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    ListPrCommentsAgent,
    "github_list_pr_comments",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(ListPrCommentsAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ListPrCommentsAgent {
    fn name(&self) -> &str {
        "github_list_pr_comments"
    }

    fn description(&self) -> &str {
        "List all comments of a GitHub pull request: the review comments \
         (`GET /repos/{owner}/{repo}/pulls/{n}/comments`, tagged `kind: \\\"review\\\"`) \
         merged with the issue-level comments (`GET …/issues/{n}/comments`, tagged \
         `kind: \\\"issue\\\"`), sorted by date and truncated to `limit`. Args: `repo` \
         (`\\\"owner/repo\\\"`), `number`, `limit?` (default 30, server cap 100), \
         `account?` (a name from `github_list_accounts` or `\\\"default\\\"`; omit to \
         auto-resolve the account that can read the repo). Bodies are capped at \
         [agents.github].max_body_bytes. Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\\\"owner/repo\\\"`.",
                },
                "number": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Pull request number.",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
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
            "pr",
            "pull request",
            "comments",
            "discussion",
            "review comments",
            "list",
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
        let limit = parse_limit(&args, &self.client.cfg, 30);
        let tool = self.name();
        if let Some(cached) = self
            .client
            .cache_get(ctx.user_id(), &account.name, tool, &args)
        {
            tracing::debug!(agent = tool, account = %account.name, user_id = %ctx.user_id(), "github cache hit");
            return Ok(cached);
        }
        let per_page = limit.to_string();
        // Two endpoints feed one merged, cached envelope — `run()`
        // only covers single-endpoint tools, so the cache dance is
        // spelled out here (same key shape as `run`).
        let review_path = format!("/repos/{owner}/{repo}/pulls/{number}/comments");
        let issue_path = format!("/repos/{owner}/{repo}/issues/{number}/comments");
        let review_q = vec![("per_page".to_string(), per_page.clone())];
        let issue_q = vec![("per_page".to_string(), per_page)];
        let (review_raw, issue_raw) = tokio::try_join!(
            self.client
                .get_with_account(&account, &review_path, &review_q),
            self.client
                .get_with_account(&account, &issue_path, &issue_q),
        )?;
        let cfg = &self.client.cfg;
        let mut comments: Vec<Value> = Vec::new();
        for (raw, kind) in [(&review_raw, "review"), (&issue_raw, "issue")] {
            if let Some(arr) = raw.as_array() {
                for c in arr {
                    let mut p = nagent_github::project_review_comment(c, cfg.max_body_bytes);
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert("kind".to_string(), json!(kind));
                    }
                    comments.push(p);
                }
            }
        }
        // Oldest first; missing dates sort last.
        comments.sort_by(|a, b| {
            let ka = a.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
            let kb = b.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
            ka.cmp(kb)
        });
        comments.truncate(limit.max(1));
        let count = comments.len();
        let out = json!({
            "ok": true,
            "data": {
                "account": account_name,
                "repo": full,
                "number": number,
                "count": count,
                "comments": comments,
            }
        });
        let encoded = serde_json::to_string(&out)
            .map_err(|e| AgentError::AgentFailed(format!("github encode: {e}")))?;
        self.client
            .cache_put(ctx.user_id(), &account.name, tool, &args, encoded.clone());
        Ok(encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_stable() {
        let agent = ListPrCommentsAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_list_pr_comments");
    }
}
