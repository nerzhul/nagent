//! `github_create_issue` — `POST /repos/{owner}/{repo}/issues`.
//!
//! One of the four scope-limited write tools (plan 1796658886857
//! §4.2 P1-2). Writes are never L3-cached: every call raises the
//! inline confirmation card, and the reason names the target
//! repository and the issue title so the user approves exactly
//! what will be created.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_write_reason, parse_account_arg, parse_repo, resolve_repo_account,
};
use crate::agents::{Agent, AgentError, UserContext};

/// Hard cap on an issue body, characters. GitHub's own limit is
/// 65536; keeping the tool well below it stops the LLM from
/// pasting an entire file into an issue.
const MAX_BODY_CHARS: usize = 20_000;
/// Cap on the title length, characters.
const MAX_TITLE_CHARS: usize = 256;

pub struct CreateIssueAgent {
    client: GithubClient,
}

impl CreateIssueAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    CreateIssueAgent,
    "github_create_issue",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(CreateIssueAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for CreateIssueAgent {
    fn name(&self) -> &str {
        "github_create_issue"
    }

    fn description(&self) -> &str {
        "Open a new GitHub issue (`POST /repos/{owner}/{repo}/issues`). WRITE: it creates \
         a public artifact on the user's repository and always asks for confirmation first. \
         Args: `repo` (`\"owner/repo\"`), `title`, `body?` (markdown, capped), `labels?` \
         (array of label names), `account?` (a name from `github_list_accounts`). \
         Returns the created issue number and URL."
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
                    "description": "Issue title (one line).",
                },
                "body": {
                    "type": "string",
                    "description": "Issue body in markdown. Optional; capped at 20000 chars.",
                },
                "labels": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Label names to attach. Optional.",
                },
                "account": account_prop(false),
            },
            "required": ["repo", "title"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &["github", "issue", "create", "open", "write", "file", "new"]
    }

    fn requires_confirmation(
        &self,
        _ctx: &UserContext,
        args: &Value,
    ) -> crate::agents::ConfirmationDecision {
        let repo = args.get("repo").and_then(Value::as_str).unwrap_or("?");
        let title = args.get("title").and_then(Value::as_str).unwrap_or("?");
        confirm_write_reason(
            self.name(),
            parse_account_arg(args).as_deref(),
            &format!("create the issue `{}` in `{repo}`", truncate(title, 120)),
        )
    }

    /// Writes are never granted L3, so the session-wide
    /// "always for this session" override is refused.
    fn allow_session_override(&self) -> bool {
        false
    }

    fn untrusted_output(&self) -> bool {
        true
    }

    async fn invoke(&self, ctx: &UserContext, args: Value) -> Result<String, AgentError> {
        let (owner, repo) = parse_repo(&args)?;
        let full = format!("{owner}/{repo}");
        let title = required_text(&args, "title", MAX_TITLE_CHARS)?;
        let mut payload = json!({ "title": title });
        if let Some(body) = optional_text(&args, "body", MAX_BODY_CHARS)? {
            payload["body"] = json!(body);
        }
        if let Some(labels) = args.get("labels").and_then(Value::as_array) {
            let names: Vec<&str> = labels.iter().filter_map(Value::as_str).collect();
            if !names.is_empty() {
                payload["labels"] = json!(names);
            }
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
            .post_with_account(&account, &format!("/repos/{owner}/{repo}/issues"), &payload)
            .await?;
        Ok(json!({
            "ok": true,
            "data": {
                "account": account.name,
                "repo": full,
                "number": created.get("number"),
                "title": created.get("title"),
                "state": created.get("state"),
                "html_url": created.get("html_url"),
            }
        })
        .to_string())
    }
}

fn required_text(args: &Value, key: &str, cap: usize) -> Result<String, AgentError> {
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
    Ok(truncate(trimmed, cap))
}

fn optional_text(args: &Value, key: &str, cap: usize) -> Result<Option<String>, AgentError> {
    match args.get(key).and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => Ok(Some(truncate(raw, cap))),
        _ => Ok(None),
    }
}

fn truncate(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_string();
    }
    s.chars().take(cap).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> CreateIssueAgent {
        CreateIssueAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ))
    }

    #[test]
    fn schema_requires_repo_and_title() {
        assert_eq!(
            agent().parameters_schema()["required"],
            json!(["repo", "title"])
        );
    }

    #[test]
    fn writes_refuse_the_session_override() {
        assert!(!agent().allow_session_override());
    }

    #[test]
    fn confirmation_names_the_target_repo_and_title() {
        let decision = agent().requires_confirmation(
            &UserContext::for_tests(
                uuid::Uuid::new_v4(),
                std::sync::Arc::new(crate::ServiceRegistry::empty()),
            ),
            &json!({"repo": "o/r", "title": "Fix the thing"}),
        );
        match decision {
            crate::agents::ConfirmationDecision::NeedsConfirmation { reason } => {
                assert!(reason.contains("github_create_issue"));
                assert!(reason.contains("`o/r`"), "got: {reason}");
                assert!(reason.contains("Fix the thing"), "got: {reason}");
            }
            other => panic!("expected NeedsConfirmation, got {other:?}"),
        }
    }

    #[test]
    fn title_and_body_are_capped() {
        let long = "x".repeat(MAX_TITLE_CHARS + 50);
        let out = required_text(&json!({ "title": long }), "title", MAX_TITLE_CHARS).unwrap();
        assert_eq!(out.chars().count(), MAX_TITLE_CHARS);
        let body = "y".repeat(MAX_BODY_CHARS + 50);
        let out = optional_text(&json!({ "body": body }), "body", MAX_BODY_CHARS)
            .unwrap()
            .unwrap();
        assert_eq!(out.chars().count(), MAX_BODY_CHARS);
    }

    #[test]
    fn empty_title_is_refused() {
        assert!(required_text(&json!({ "title": "   " }), "title", 10).is_err());
    }
}
