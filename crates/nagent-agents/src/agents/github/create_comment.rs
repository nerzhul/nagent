//! `github_create_issue_comment` (`POST /repos/{owner}/{repo}/issues/{n}/comments`)
//! and `github_add_pr_comment` (`POST /repos/{owner}/{repo}/pulls/{n}/comments`).
//!
//! Both are scope-limited write tools (plan 1796658886857 §4.2
//! P1-2): confirmation-on-write, never L3. They differ only in
//! whether the target number is an issue or a PR — note that
//! `/issues/{n}/comments` also accepts PR numbers (GitHub models
//! PRs as issues for the comment thread), so
//! `github_create_issue_comment` covers the timeline-comment case
//! and `github_add_pr_comment` covers the code-review-comment case.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_write_reason, parse_account_arg, parse_number, parse_repo,
    resolve_repo_account,
};
use crate::agents::{Agent, AgentError, UserContext};

/// Hard cap on a comment body, characters — a review comment must
/// stay reviewable, not become a second diff.
const MAX_COMMENT_CHARS: usize = 20_000;

/// Which endpoint a comment lands on.
#[derive(Clone, Copy)]
enum CommentTarget {
    Issue,
    PullRequest,
}

impl CommentTarget {
    fn path(self, owner: &str, repo: &str, number: u64) -> String {
        match self {
            CommentTarget::Issue => format!("/repos/{owner}/{repo}/issues/{number}/comments"),
            CommentTarget::PullRequest => format!("/repos/{owner}/{repo}/pulls/{number}/comments"),
        }
    }

    fn noun(self) -> &'static str {
        match self {
            CommentTarget::Issue => "issue",
            CommentTarget::PullRequest => "pull request",
        }
    }

    /// `github_add_pr_comment` additionally accepts a `path` +
    /// `line` pair, which turns the comment into an inline review
    /// comment on that file position (GitHub requires the PR head
    /// commit, which the API resolves from `commit_id` when the
    /// caller omits it).
    fn supports_inline(self) -> bool {
        matches!(self, CommentTarget::PullRequest)
    }
}

pub struct CreateIssueCommentAgent {
    client: GithubClient,
    target: CommentTarget,
}

impl CreateIssueCommentAgent {
    pub fn issue(client: GithubClient) -> Self {
        Self {
            client,
            target: CommentTarget::Issue,
        }
    }

    pub fn pull_request(client: GithubClient) -> Self {
        Self {
            client,
            target: CommentTarget::PullRequest,
        }
    }

    fn name_for(&self) -> &'static str {
        match self.target {
            CommentTarget::Issue => "github_create_issue_comment",
            CommentTarget::PullRequest => "github_add_pr_comment",
        }
    }
}

crate::agents::agent_descriptor!(
    CreateIssueCommentAgent,
    "github_create_issue_comment",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(CreateIssueCommentAgent::issue(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

crate::agents::agent_descriptor!(
    CreateIssueCommentAgent,
    DESCRIPTOR_PR,
    "github_add_pr_comment",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(CreateIssueCommentAgent::pull_request(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for CreateIssueCommentAgent {
    fn name(&self) -> &str {
        self.name_for()
    }

    fn description(&self) -> &str {
        match self.target {
            CommentTarget::Issue => {
                "Post a comment on a GitHub issue (`POST /repos/{owner}/{repo}/issues/{n}/comments`). \
                 WRITE: visible to everyone watching the repository; always asks for confirmation. \
                 Args: `repo` (`\"owner/repo\"`), `number` (issue number), `body` (markdown), \
                 `account?`. Returns the created comment id and URL."
            }
            CommentTarget::PullRequest => {
                "Post a comment on a GitHub pull request (`POST /repos/{owner}/{repo}/pulls/{n}/comments`). \
                 WRITE: visible to everyone watching the repository; always asks for confirmation. \
                 Args: `repo` (`\"owner/repo\"`), `number` (PR number), `body` (markdown), \
                 `path?` + `line?` for an inline diff comment, `account?`. Returns the comment id and URL."
            }
        }
    }

    fn parameters_schema(&self) -> Value {
        let mut props = json!({
            "repo": {
                "type": "string",
                "description": "Repository as `\"owner/repo\"`.",
            },
            "number": {
                "type": "integer",
                "minimum": 1,
                "description": format!("{} number.", capitalize(self.target.noun())),
            },
            "body": {
                "type": "string",
                "description": "Comment body in markdown. Capped at 20000 chars.",
            },
            "account": account_prop(false),
        });
        if self.target.supports_inline() {
            props["path"] = json!({
                "type": "string",
                "description": "File path for an inline review comment (optional).",
            });
            props["line"] = json!({
                "type": "integer",
                "minimum": 1,
                "description": "Line number for an inline review comment (optional; needs `path`).",
            });
        }
        json!({
            "type": "object",
            "properties": props,
            "required": ["repo", "number", "body"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        match self.target {
            CommentTarget::Issue => &["github", "issue", "comment", "reply", "write", "post"],
            CommentTarget::PullRequest => &["github", "pr", "review", "comment", "inline", "write"],
        }
    }

    fn requires_confirmation(
        &self,
        _ctx: &UserContext,
        args: &Value,
    ) -> crate::agents::ConfirmationDecision {
        let repo = args.get("repo").and_then(Value::as_str).unwrap_or("?");
        let number = args.get("number").and_then(Value::as_u64).unwrap_or(0);
        confirm_write_reason(
            self.name(),
            parse_account_arg(args).as_deref(),
            &format!("post a comment on {} {repo}#{number}", self.target.noun()),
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
        let number = parse_number(&args)?;
        let body = args
            .get("body")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AgentError::InvalidArguments("`body` (non-empty string) is required".into())
            })?;
        let mut payload = json!({ "body": cap(body, MAX_COMMENT_CHARS) });
        if self.target.supports_inline()
            && let (Some(path), Some(line)) = (
                args.get("path").and_then(Value::as_str),
                args.get("line").and_then(Value::as_u64),
            )
        {
            if line == 0 {
                return Err(AgentError::InvalidArguments(
                    "`line` must be a positive integer".into(),
                ));
            }
            payload["path"] = json!(path);
            payload["line"] = json!(line);
            payload["side"] = json!("RIGHT");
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
            .post_with_account(&account, &self.target.path(&owner, &repo, number), &payload)
            .await?;
        Ok(json!({
            "ok": true,
            "data": {
                "account": account.name,
                "repo": full,
                "number": number,
                "comment_id": created.get("id"),
                "html_url": created.get("html_url"),
            }
        })
        .to_string())
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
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

    fn client() -> GithubClient {
        GithubClient::new(crate::GithubAgentConfig::default(), reqwest::Client::new())
    }

    #[test]
    fn names_and_paths_match_their_target() {
        let issue = CreateIssueCommentAgent::issue(client());
        let pr = CreateIssueCommentAgent::pull_request(client());
        assert_eq!(issue.name(), "github_create_issue_comment");
        assert_eq!(pr.name(), "github_add_pr_comment");
        assert_eq!(
            CommentTarget::Issue.path("o", "r", 7),
            "/repos/o/r/issues/7/comments"
        );
        assert_eq!(
            CommentTarget::PullRequest.path("o", "r", 7),
            "/repos/o/r/pulls/7/comments"
        );
    }

    #[test]
    fn only_the_pr_agent_accepts_inline_position() {
        let issue_props =
            CreateIssueCommentAgent::issue(client()).parameters_schema()["properties"]
                .get("path")
                .cloned();
        assert!(issue_props.is_none(), "issue comments have no inline path");
        let pr_schema = CreateIssueCommentAgent::pull_request(client()).parameters_schema();
        assert!(pr_schema["properties"].get("path").is_some());
        assert!(pr_schema["properties"].get("line").is_some());
    }

    #[test]
    fn writes_refuse_the_session_override() {
        assert!(!CreateIssueCommentAgent::issue(client()).allow_session_override());
        assert!(!CreateIssueCommentAgent::pull_request(client()).allow_session_override());
    }

    #[test]
    fn body_is_capped() {
        let long = "z".repeat(MAX_COMMENT_CHARS + 10);
        assert_eq!(
            cap(&long, MAX_COMMENT_CHARS).chars().count(),
            MAX_COMMENT_CHARS
        );
    }
}
