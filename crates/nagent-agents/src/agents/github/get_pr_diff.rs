//! `github_get_pr_diff` — `GET /repos/{owner}/{repo}/pulls/{n}`
//! with `Accept: application/vnd.github.v3.diff`, so upstream
//! answers a unified diff instead of JSON. The whole diff is
//! capped at `[agents.github].max_diff_bytes`.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::{GithubClient, truncate};
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_number, parse_repo,
    resolve_repo_account, run_text,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct GetPrDiffAgent {
    client: GithubClient,
}

impl GetPrDiffAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    GetPrDiffAgent,
    "github_get_pr_diff",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(GetPrDiffAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for GetPrDiffAgent {
    fn name(&self) -> &str {
        "github_get_pr_diff"
    }

    fn description(&self) -> &str {
        "Fetch the full unified diff of a GitHub pull request \
         (`GET /repos/{owner}/{repo}/pulls/{n}` with the diff `Accept` header). \
         Args: `repo` (`\\\"owner/repo\\\"`), `number`, `account?` (a name from \
         `github_list_accounts` or `\\\"default\\\"`; omit to auto-resolve the account \
         that can read the repo). The diff is returned as text, capped at \
         [agents.github].max_diff_bytes with a `truncated` flag. Read-only."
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
            "diff",
            "patch",
            "changes",
            "review",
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
        let path = format!("/repos/{owner}/{repo}/pulls/{number}");
        run_text(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), Vec::new(), nagent_github::ACCEPT_DIFF),
            move |text, cfg| {
                json!({
                    "ok": true,
                    "data": {
                        "account": account_name,
                        "repo": full,
                        "number": number,
                        "truncated": text.len() > cfg.max_diff_bytes,
                        "max_diff_bytes": cfg.max_diff_bytes,
                        "diff": truncate(text, cfg.max_diff_bytes),
                    }
                })
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_stable() {
        let agent = GetPrDiffAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_get_pr_diff");
    }
}
