//! `github_get_pr_files` — `GET /repos/{owner}/{repo}/pulls/{n}/files`
//! (paginated). Each file's `patch` is capped at
//! `[agents.github].max_patch_bytes`; the page walk is bounded by
//! `[agents.github].max_files_pages`.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_limit, parse_number, parse_repo,
    resolve_repo_account, run_pages,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct GetPrFilesAgent {
    client: GithubClient,
}

impl GetPrFilesAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    GetPrFilesAgent,
    "github_get_pr_files",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(GetPrFilesAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for GetPrFilesAgent {
    fn name(&self) -> &str {
        "github_get_pr_files"
    }

    fn description(&self) -> &str {
        "List the files changed by a GitHub pull request \
         (`GET /repos/{owner}/{repo}/pulls/{n}/files`, paginated up to \
         [agents.github].max_files_pages pages). Args: `repo` (`\\\"owner/repo\\\"`), \
         `number`, `limit?` (per page, default 100, server cap 100), `account?` (a name \
         from `github_list_accounts` or `\\\"default\\\"`; omit to auto-resolve the account \
         that can read the repo). Each file carries filename, status, additions/deletions, \
         and its patch capped at [agents.github].max_patch_bytes (with a `patch_truncated` \
         flag). `more_pages_available` is true when the page cap stopped the walk early. \
         Read-only."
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
                    "default": 100,
                    "description": "Files per page (up to max_files_pages pages are fetched).",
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
            "files",
            "changed files",
            "patch",
            "diff",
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
        let limit = parse_limit(&args, &self.client.cfg, 100);
        let max_pages = self.client.cfg.max_files_pages;
        let path = format!("/repos/{owner}/{repo}/pulls/{number}/files");
        let query = vec![("per_page".to_string(), limit.to_string())];
        run_pages(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), query),
            move |raw, cfg| {
                let items = raw
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let files: Vec<Value> = items
                    .iter()
                    .map(|f| nagent_github::project_file_change(f, cfg.max_patch_bytes))
                    .collect();
                let complete = raw
                    .get("complete")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                json!({
                    "ok": true,
                    "data": {
                        "account": account_name,
                        "repo": full,
                        "number": number,
                        "count": files.len(),
                        "pages_fetched": raw.get("pages_fetched"),
                        "max_files_pages": max_pages,
                        "more_pages_available": !complete,
                        "files": files,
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
        let agent = GetPrFilesAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_get_pr_files");
    }
}
