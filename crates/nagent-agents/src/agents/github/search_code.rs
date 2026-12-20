//! `github_search_code` — `GET /search/code?q=…`. The query
//! **must** carry a `repo:owner/name` qualifier so a search stays
//! scoped (and cheap against the rate limit); unscoped code
//! search is rejected before any network call.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{account_prop, confirm_reason_for, parse_account_arg, parse_limit, run, run_all};
use crate::agents::{Agent, AgentError, UserContext};

pub struct SearchCodeAgent {
    client: GithubClient,
}

impl SearchCodeAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

/// A code-search query is only allowed when it scopes the search
/// to at least one repo (`repo:owner/name` qualifier).
fn requires_repo_qualifier(query: &str) -> bool {
    query
        .split_whitespace()
        .any(|tok| tok.starts_with("repo:") && tok.len() > "repo:".len())
}

crate::agents::agent_descriptor!(
    SearchCodeAgent,
    "github_search_code",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(SearchCodeAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for SearchCodeAgent {
    fn name(&self) -> &str {
        "github_search_code"
    }

    fn description(&self) -> &str {
        "Search code on GitHub (`GET /search/code?q=…`). The `query` uses GitHub \
         code-search syntax and MUST include a `repo:owner/name` qualifier (e.g. \
         `repo:octo/hello fn main language:rust`) so the search stays scoped to one \
         repository — unscoped queries are rejected. Args: `query` (required), `limit?` \
         (default 30, server cap 100), `account?` (a name from `github_list_accounts`, \
         `\\\"default\\\"`, or `\\\"all\\\"` to fan the same query out across every \
         configured account and merge the hits, each tagged with its `account`; \
         `total_count` is the sum across accounts). Returns total_count plus matching \
         files (name, path, repo, sha, URL). Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "GitHub code search query, MUST contain a `repo:owner/name` qualifier, e.g. `repo:octo/hello fn main language:rust`.",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
                },
                "account": account_prop(true),
            },
            "required": ["query"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &["github", "search", "code", "find", "grep", "query", "repo:"]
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
        let query = args
            .get("query")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments(
                    "`query` is required (GitHub code search syntax, e.g. \
                     `repo:octo/hello fn main language:rust`)"
                        .into(),
                )
            })?
            .to_string();
        if !requires_repo_qualifier(&query) {
            return Err(AgentError::InvalidArguments(
                "`query` must include a `repo:owner/name` qualifier so the code search \
                 stays scoped to one repository (e.g. `repo:octo/hello fn main`)"
                    .into(),
            ));
        }
        let limit = parse_limit(&args, &self.client.cfg, 30);
        let q = vec![
            ("q".to_string(), query),
            ("per_page".to_string(), limit.to_string()),
        ];
        let account_arg = parse_account_arg(&args);
        if account_arg.as_deref() == Some(nagent_github::ALL_ACCOUNTS) {
            return self.invoke_all(ctx, &args, q, limit).await;
        }
        let account = self
            .client
            .resolve_account(ctx, account_arg.as_deref())
            .await?;
        let name = account.name.clone();
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            ("/search/code", q),
            move |raw, _cfg| {
                let items: Vec<Value> = raw
                    .get("items")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().map(nagent_github::project_code_hit).collect())
                    .unwrap_or_default();
                json!({
                    "ok": true,
                    "data": {
                        "account": name,
                        "total_count": raw.get("total_count"),
                        "count": items.len(),
                        "items": items,
                    }
                })
            },
        )
        .await
    }
}

impl SearchCodeAgent {
    /// `account: "all"` — the same scoped query fanned out across
    /// every configured account; hits merged, tagged `"account"`,
    /// deduped by the hit identity, sorted by `html_url` (code hits
    /// carry no date); `total_count` is the sum of the per-account
    /// totals; per-account failures land in `account_errors`.
    async fn invoke_all(
        &self,
        ctx: &UserContext,
        args: &Value,
        q: Vec<(String, String)>,
        limit: usize,
    ) -> Result<String, AgentError> {
        let client = self.client.clone();
        let call = move |acc: super::Account| {
            let client = client.clone();
            let q = q.clone();
            async move {
                let raw = client.get_with_account(&acc, "/search/code", &q).await?;
                let items: Vec<Value> = raw
                    .get("items")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().map(nagent_github::project_code_hit).collect())
                    .unwrap_or_default();
                let meta = json!({ "total_count": raw.get("total_count") });
                Ok((items, meta))
            }
        };
        let (merged, account_errors, account_meta) = run_all(
            &self.client,
            ctx,
            self.name(),
            args,
            limit,
            "html_url",
            call,
        )
        .await?;
        let total_count: u64 = account_meta
            .values()
            .filter_map(|m| m.get("total_count").and_then(|v| v.as_u64()))
            .sum();
        let out = json!({
            "ok": true,
            "data": {
                "account": "all",
                "total_count": total_count,
                "count": merged.len(),
                "items": merged,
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

    #[test]
    fn repo_qualifier_is_required() {
        assert!(requires_repo_qualifier("repo:octo/hello fn main"));
        assert!(requires_repo_qualifier(
            "fn main repo:octo/hello language:rust"
        ));
        assert!(!requires_repo_qualifier("fn main"));
        assert!(!requires_repo_qualifier("repo:"));
        assert!(!requires_repo_qualifier("user:octo repo-ish:x"));
    }

    #[test]
    fn name_is_stable() {
        let agent = SearchCodeAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_search_code");
    }
}
