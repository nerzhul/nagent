//! `github_create_pr` — `POST /repos/{owner}/{repo}/pulls`.
//!
//! The most consequential of the write tools (plan 1796658886857
//! §4.2 P1-2), so it is pinned to **draft** PRs: the `draft` flag
//! is hardcoded `true` and not exposed as an argument. A draft PR
//! is reviewable but cannot be merged, which keeps the harness
//! ceiling from §9.3 ("PRs the harness opens are always draft; a
//! human merges") true by construction rather than by prompt.
//!
//! The tool never pushes a branch: `head` must already exist on the
//! remote (the user's own push, per AGENTS.md §7).

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_write_reason, parse_account_arg, parse_repo, resolve_repo_account,
};
use crate::agents::{Agent, AgentError, UserContext};

const MAX_BODY_CHARS: usize = 20_000;
const MAX_TITLE_CHARS: usize = 256;
const MAX_REF_CHARS: usize = 256;

pub struct CreatePrAgent {
    client: GithubClient,
}

impl CreatePrAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    CreatePrAgent,
    "github_create_pr",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(CreatePrAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for CreatePrAgent {
    fn name(&self) -> &str {
        "github_create_pr"
    }

    fn description(&self) -> &str {
        "Open a **draft** pull request (`POST /repos/{owner}/{repo}/pulls` with `draft: true`). \
         WRITE: always asks for confirmation. The `head` branch must ALREADY be pushed — this \
         tool never pushes (the human does). Draft is forced: the agent cannot open a \
         mergeable PR. Args: `repo` (`\"owner/repo\"`), `title`, `head` (source branch), \
         `base` (target branch, e.g. `main`), `body?`, `account?`. \
         Returns the PR number and URL."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\"owner/repo\"`.",
                },
                "title": {
                    "type": "string",
                    "description": "Pull request title.",
                },
                "head": {
                    "type": "string",
                    "description": "Source branch, already present on the remote (`owner:branch` \
                                    accepted for a cross-repository PR).",
                },
                "base": {
                    "type": "string",
                    "description": "Target branch, e.g. `main`.",
                },
                "body": {
                    "type": "string",
                    "description": "Pull request body in markdown. Optional; capped at 20000 chars.",
                },
                "account": account_prop(false),
            },
            "required": ["repo", "title", "head", "base"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github", "pr", "pull", "request", "create", "draft", "write",
        ]
    }

    fn requires_confirmation(
        &self,
        _ctx: &UserContext,
        args: &Value,
    ) -> crate::agents::ConfirmationDecision {
        let repo = args.get("repo").and_then(Value::as_str).unwrap_or("?");
        let head = args.get("head").and_then(Value::as_str).unwrap_or("?");
        let base = args.get("base").and_then(Value::as_str).unwrap_or("?");
        confirm_write_reason(
            self.name(),
            parse_account_arg(args).as_deref(),
            &format!("open a DRAFT pull request `{head}` → `{base}` in `{repo}`"),
        )
    }

    /// Writes are never granted L3 — no session-wide override.
    fn allow_session_override(&self) -> bool {
        false
    }

    fn untrusted_output(&self) -> bool {
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let (owner, repo) = parse_repo(&args)?;
        let full = format!("{owner}/{repo}");
        let title = required_ref(&args, "title", MAX_TITLE_CHARS)?;
        let head = required_ref(&args, "head", MAX_REF_CHARS)?;
        let base = required_ref(&args, "base", MAX_REF_CHARS)?;
        let mut payload = json!({
            "title": title,
            "head": head,
            "base": base,
            "draft": true,
        });
        if let Some(body) = args
            .get("body")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            payload["body"] = json!(cap(body, MAX_BODY_CHARS));
        }
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let created = self
            .client
            .post_with_account(&account, &format!("/repos/{owner}/{repo}/pulls"), &payload)
            .await?;
        Ok(json!({
            "ok": true,
            "data": {
                "account": account.name,
                "repo": full,
                "number": created.get("number"),
                "title": created.get("title"),
                "draft": created.get("draft"),
                "state": created.get("state"),
                "head": head,
                "base": base,
                "html_url": created.get("html_url"),
            }
        })
        .to_string())
    }
}

fn required_ref(args: &Value, key: &str, limit: usize) -> Result<String, AgentError> {
    let raw = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgentError::InvalidArguments(format!("`{key}` (string) is required")))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidArguments(format!(
            "`{key}` must not be empty"
        )));
    }
    Ok(cap(trimmed, limit))
}

fn cap(s: &str, limit: usize) -> String {
    if s.chars().count() <= limit {
        return s.to_string();
    }
    s.chars().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> CreatePrAgent {
        CreatePrAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ))
    }

    #[test]
    fn schema_requires_the_branch_pair() {
        assert_eq!(
            agent().parameters_schema()["required"],
            json!(["repo", "title", "head", "base"])
        );
    }

    #[test]
    fn schema_exposes_no_draft_switch() {
        let schema = agent().parameters_schema();
        assert!(
            schema["properties"].get("draft").is_none(),
            "draft is forced true; exposing it would let the model open a mergeable PR"
        );
    }

    #[test]
    fn confirmation_says_draft_and_names_both_branches() {
        let decision = agent().requires_confirmation(
            &UserContext::for_tests(
                uuid::Uuid::new_v4(),
                std::sync::Arc::new(crate::ServiceRegistry::empty()),
            ),
            &json!({"repo": "o/r", "title": "t", "head": "feat", "base": "main"}),
        );
        match decision {
            crate::agents::ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("DRAFT"), "got: {reason}");
                assert!(reason.contains("`feat`"), "got: {reason}");
                assert!(reason.contains("`main`"), "got: {reason}");
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
    }

    #[test]
    fn writes_refuse_the_session_override() {
        assert!(!agent().allow_session_override());
    }
}
