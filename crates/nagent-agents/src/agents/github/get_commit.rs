//! `github_get_commit` — `GET /repos/{owner}/{repo}/commits/{sha}`.
//! The `files` array and each file's `patch` are capped like the
//! PR-files tool (`[agents.github].max_patch_bytes`).

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_git_ref, parse_repo,
    resolve_repo_account, run,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct GetCommitAgent {
    client: GithubClient,
}

impl GetCommitAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    GetCommitAgent,
    "github_get_commit",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(GetCommitAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for GetCommitAgent {
    fn name(&self) -> &str {
        "github_get_commit"
    }

    fn description(&self) -> &str {
        "Fetch one commit in full (`GET /repos/{owner}/{repo}/commits/{sha}`): sha, full \
         message, author/committer, parents, diff stats, and the changed files with each \
         patch capped at [agents.github].max_patch_bytes. Args: `repo` \
         (`\\\"owner/repo\\\"`), `sha` (commit SHA or ref), `account?` (a name from \
         `github_list_accounts` or `\\\"default\\\"`; omit to auto-resolve the account \
         that can read the repo). Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\\\"owner/repo\\\"`.",
                },
                "sha": {
                    "type": "string",
                    "description": "Commit SHA (or a ref that resolves to one, e.g. a branch name).",
                },
                "account": account_prop(false),
            },
            "required": ["repo", "sha"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github", "commit", "sha", "diff", "changes", "files", "patch", "get",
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
        // Validate the ref before any network call (it lands in
        // the URL path).
        let sha = parse_git_ref(&args, "sha")?.ok_or_else(|| {
            AgentError::InvalidArguments("`sha` is required (commit SHA or ref)".into())
        })?;
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let account_name = account.name.clone();
        let path = format!("/repos/{owner}/{repo}/commits/{sha}");
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), Vec::new()),
            move |raw, cfg| {
                let detail = nagent_github::project_commit_detail(raw, cfg.max_patch_bytes);
                let mut data = serde_json::Map::new();
                data.insert("account".to_string(), json!(account_name));
                data.insert("repo".to_string(), json!(full));
                if let Some(d) = detail.as_object() {
                    for (k, v) in d {
                        data.insert(k.clone(), v.clone());
                    }
                }
                json!({
                    "ok": true,
                    "data": Value::Object(data),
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
        let agent = GetCommitAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_get_commit");
    }
}
