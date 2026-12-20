//! `github_get_repo_tree` — `GET /git/trees/{ref}?recursive=1`.
//! The entry list is capped at `[agents.github].max_tree_entries`
//! with a `truncated` flag (upstream truncation is surfaced too).

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_git_ref, parse_repo,
    resolve_repo_account, run,
};
use crate::agents::{Agent, AgentError, UserContext};

pub struct GetRepoTreeAgent {
    client: GithubClient,
}

impl GetRepoTreeAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    GetRepoTreeAgent,
    "github_get_repo_tree",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(GetRepoTreeAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for GetRepoTreeAgent {
    fn name(&self) -> &str {
        "github_get_repo_tree"
    }

    fn description(&self) -> &str {
        "List the full file tree of a GitHub repository \
         (`GET /git/trees/{ref}?recursive=1`). Args: `repo` (`\\\"owner/repo\\\"`), \
         `ref?` (branch / tag / commit SHA; defaults to `HEAD`, i.e. the default branch), \
         `account?` (a name from `github_list_accounts` or `\\\"default\\\"`; omit to \
         auto-resolve the account that can read the repo). Entries carry path, type \
         (blob/tree), mode, sha, and size for blobs. The list is capped at \
         [agents.github].max_tree_entries entries with a `truncated` flag when clipped \
         (or when GitHub itself truncated the walk). Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\\\"owner/repo\\\"`.",
                },
                "ref": {
                    "type": "string",
                    "description": "Optional branch, tag, or commit SHA (e.g. `main`, `v1.2.0`). Defaults to HEAD (the default branch).",
                },
                "account": account_prop(false),
            },
            "required": ["repo"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github",
            "repo",
            "tree",
            "files",
            "structure",
            "directory",
            "explore",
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
        let git_ref = parse_git_ref(&args, "ref")?.unwrap_or_else(|| "HEAD".to_string());
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let account_name = account.name.clone();
        let path = format!("/git/trees/{git_ref}");
        let query = vec![("recursive".to_string(), "1".to_string())];
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), query),
            move |raw, cfg| {
                let tree = nagent_github::project_tree_entries(raw, cfg.max_tree_entries);
                let mut data = serde_json::Map::new();
                data.insert("account".to_string(), json!(account_name));
                data.insert("repo".to_string(), json!(full));
                data.insert("ref".to_string(), json!(git_ref));
                data.insert("max_tree_entries".to_string(), json!(cfg.max_tree_entries));
                if let Some(t) = tree.as_object() {
                    for (k, v) in t {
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
        let agent = GetRepoTreeAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_get_repo_tree");
    }
}
