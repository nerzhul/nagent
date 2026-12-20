//! `github_list_org_repos` — `GET /orgs/{org}/repos` (optionally
//! `type=` filtered). Account-scoped like the other
//! non-repo tools: `account: "all"` fans the same org out across
//! every configured account and merges the repos (tagged
//! `"account"`, deduped by upstream `id`).

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_enum, parse_limit, run, run_all,
};
use crate::agents::{Agent, AgentError, UserContext};

const TYPES: &[&str] = &["all", "public", "private", "forks", "sources", "member"];

pub struct ListOrgReposAgent {
    client: GithubClient,
}

impl ListOrgReposAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

/// Parse the `org` argument: a GitHub login validated with the
/// same owner-name rules as `repo` owners, before any network
/// call.
fn parse_org(args: &Value) -> Result<String, AgentError> {
    let raw = args
        .get("org")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .ok_or_else(|| {
            AgentError::InvalidArguments("`org` is required (the organization login)".into())
        })?;
    if nagent_github::valid_owner_name(raw) {
        Ok(raw.to_string())
    } else {
        Err(AgentError::InvalidArguments(format!(
            "`org` is not a valid GitHub organization login: `{raw}`"
        )))
    }
}

crate::agents::agent_descriptor!(
    ListOrgReposAgent,
    "github_list_org_repos",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(ListOrgReposAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ListOrgReposAgent {
    fn name(&self) -> &str {
        "github_list_org_repos"
    }

    fn description(&self) -> &str {
        "List the repositories of a GitHub organization \
         (`GET /orgs/{org}/repos`). Args: `org` (the organization login), `type?` \
         (all/public/private/forks/sources/member, default all), `limit?` (default 30, \
         server cap 100), `account?` (a name from `github_list_accounts`, `\\\"default\\\"`, \
         or `\\\"all\\\"` to fan the same org out across every configured account and \
         merge the repos, each tagged with its `account`). Each repo carries full_name, \
         description, private/archived flags, default branch, language, stars, forks, \
         open issues, last push, and URL. Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "org": {
                    "type": "string",
                    "description": "Organization login, e.g. `octokit`.",
                },
                "type": {
                    "type": "string",
                    "enum": TYPES,
                    "default": "all",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
                },
                "account": account_prop(true),
            },
            "required": ["org"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github",
            "org",
            "organization",
            "repos",
            "repositories",
            "list",
            "stars",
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
        let org = parse_org(&args)?;
        let repo_type = parse_enum(&args, "type", TYPES, "all")?;
        let limit = parse_limit(&args, &self.client.cfg, 30);
        let account_arg = parse_account_arg(&args);
        let query = vec![
            ("type".to_string(), repo_type),
            ("per_page".to_string(), limit.to_string()),
        ];
        if account_arg.as_deref() == Some(nagent_github::ALL_ACCOUNTS) {
            return self.invoke_all(ctx, &args, &org, query, limit).await;
        }
        let account = self
            .client
            .resolve_account(ctx, account_arg.as_deref())
            .await?;
        let name = account.name.clone();
        let path = format!("/orgs/{org}/repos");
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), query),
            move |raw, _cfg| {
                let repos: Vec<Value> = raw
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(nagent_github::project_repo_list_item)
                            .collect()
                    })
                    .unwrap_or_default();
                json!({
                    "ok": true,
                    "data": {
                        "account": name,
                        "org": org,
                        "count": repos.len(),
                        "repos": repos,
                    }
                })
            },
        )
        .await
    }
}

impl ListOrgReposAgent {
    /// `account: "all"` fan-out: the same org queried on every
    /// configured account; repos merged, tagged `"account"`,
    /// deduped by upstream `id`, sorted by `pushed_at` desc.
    async fn invoke_all(
        &self,
        ctx: &UserContext,
        args: &Value,
        org: &str,
        query: Vec<(String, String)>,
        limit: usize,
    ) -> Result<String, AgentError> {
        let org = org.to_string();
        let client = self.client.clone();
        let org_for_call = org.clone();
        let call = move |acc: super::Account| {
            let client = client.clone();
            let org = org_for_call.clone();
            let query = query.clone();
            async move {
                let path = format!("/orgs/{org}/repos");
                let raw = client.get_with_account(&acc, &path, &query).await?;
                // Repo objects carry an upstream `id`; re-attach it
                // so `merge_tagged` dedupes on it.
                let items: Vec<Value> = raw
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|r| {
                                let mut p = nagent_github::project_repo_list_item(r);
                                if let Some(obj) = p.as_object_mut() {
                                    obj.insert(
                                        "id".to_string(),
                                        r.get("id").cloned().unwrap_or(Value::Null),
                                    );
                                }
                                p
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok((items, Value::Null))
            }
        };
        let (merged, account_errors, _meta) = run_all(
            &self.client,
            ctx,
            self.name(),
            args,
            limit,
            "pushed_at",
            call,
        )
        .await?;
        let out = json!({
            "ok": true,
            "data": {
                "account": "all",
                "org": org,
                "count": merged.len(),
                "repos": merged,
                "account_errors": Value::Object(account_errors),
            }
        });
        let encoded = serde_json::to_string(&out)
            .map_err(|e| AgentError::AgentFailed(format!("github encode: {e}")))?;
        self.client.cache_put(
            ctx.user_id(),
            nagent_github::ALL_ACCOUNTS,
            self.name(),
            args,
            encoded.clone(),
        );
        Ok(encoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_org_validates_the_login() {
        assert_eq!(parse_org(&json!({"org": "octokit"})).unwrap(), "octokit");
        assert!(parse_org(&json!({"org": "../etc"})).is_err());
        assert!(parse_org(&json!({"org": "a/b"})).is_err());
        assert!(parse_org(&json!({})).is_err());
    }

    #[test]
    fn name_is_stable() {
        let agent = ListOrgReposAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_list_org_repos");
    }
}
