//! `github_list_pr_commits` — `GET /repos/{owner}/{repo}/pulls/{n}/commits`.
//! Only the first line of each commit message is kept.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_limit, parse_number, parse_repo,
    resolve_repo_account, run,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct ListPrCommitsAgent {
    client: GithubClient,
}

impl ListPrCommitsAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    ListPrCommitsAgent,
    "github_list_pr_commits",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(ListPrCommitsAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ListPrCommitsAgent {
    fn name(&self) -> &str {
        "github_list_pr_commits"
    }

    fn description(&self) -> &str {
        "List the commits of a GitHub pull request \
         (`GET /repos/{owner}/{repo}/pulls/{n}/commits`). Args: `repo` \
         (`\\\"owner/repo\\\"`), `number`, `limit?` (default 30, server cap 100), \
         `account?` (a name from `github_list_accounts` or `\\\"default\\\"`; omit to \
         auto-resolve the account that can read the repo). Each commit carries its sha, \
         the first line of its message, its author, and its date. Read-only."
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
            "commits",
            "history",
            "sha",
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
        let path = format!("/repos/{owner}/{repo}/pulls/{number}/commits");
        let query = vec![("per_page".to_string(), limit.to_string())];
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), query),
            move |raw, _cfg| {
                let commits: Vec<Value> = raw
                    .as_array()
                    .map(|arr| arr.iter().map(nagent_github::project_pr_commit).collect())
                    .unwrap_or_default();
                json!({
                    "ok": true,
                    "data": {
                        "account": account_name,
                        "repo": full,
                        "number": number,
                        "count": commits.len(),
                        "commits": commits,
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
        let agent = ListPrCommitsAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_list_pr_commits");
    }
}
