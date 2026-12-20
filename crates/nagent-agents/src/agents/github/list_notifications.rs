//! `github_list_notifications` — `GET /notifications`.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{account_prop, confirm_reason_for, parse_account_arg, parse_limit, run, run_all};
use crate::agents::{Agent, AgentError, UserContext};

pub struct ListNotificationsAgent {
    client: GithubClient,
}

impl ListNotificationsAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

fn project_notification(n: &Value) -> Value {
    json!({
        // `id` feeds the `account: "all"` dedupe (merge_tagged).
        "id": n.get("id"),
        "reason": n.get("reason"),
        "unread": n.get("unread"),
        "subject_type": n.get("subject").and_then(|s| s.get("type")),
        "subject_title": n.get("subject").and_then(|s| s.get("title")),
        "subject_html_url": subject_browser_url(n),
        "repository": n.get("repository").and_then(|r| r.get("full_name")),
        "updated_at": n.get("updated_at"),
    })
}

/// Browser link for a notification's subject.
///
/// `subject.url` is a REST **API** link
/// (`https://api.github.com/repos/{o}/{r}/pulls/{n}`); quoting it in
/// a report (the daily-brief digest tells the LLM to name links)
/// lands a dead link in the browser. Rebuild the web URL from the
/// notification's own `repository.html_url` — same API instance, so
/// a custom `base_url` (GHE-style) converts correctly too — plus the
/// subject's trailing `{kind}/{id}`: `pulls`→`pull`, `commits`→
/// `commit`, `issues` stays, and `releases/{id}` degrades to the
/// repo's releases index (the notification does not carry the
/// release tag). Anything unmappable yields `None` rather than an
/// unusable API link.
fn subject_browser_url(n: &Value) -> Option<String> {
    let repo = n.get("repository")?.get("html_url")?.as_str()?;
    let url = n.get("subject")?.get("url")?.as_str()?;
    let (_, tail) = url.rsplit_once("/repos/")?;
    let (prefix, id) = tail.rsplit_once('/')?;
    let kind = prefix.rsplit_once('/')?.1;
    let web = match kind {
        "pulls" => format!("{repo}/pull/{id}"),
        "issues" => format!("{repo}/issues/{id}"),
        "commits" => format!("{repo}/commit/{id}"),
        "releases" => format!("{repo}/releases"),
        _ => return None,
    };
    Some(web)
}

crate::agents::agent_descriptor!(
    ListNotificationsAgent,
    "github_list_notifications",
    "github-agent",
    confirm: OnArgs, |cfgs, pool| {
        Ok(Box::new(ListNotificationsAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ListNotificationsAgent {
    fn name(&self) -> &str {
        "github_list_notifications"
    }

    fn description(&self) -> &str {
        "List the authenticated user's GitHub notifications (`GET /notifications`): inbox \
         items for mentions, reviews, assignments, etc., each with reason, unread flag, \
         subject title/type, subject browser link, repository, and update date. Cite the \
         `subject_html_url` links in reports — they open in a browser. Args: `unread_only?` \
         (default false — pass true to see only unread), `limit?` (default 30, server cap \
         100), `account?` (a name from `github_list_accounts`, `\"default\"`, or `\"all\"` to \
         merge every configured account's notifications, each tagged with its `account`). \
         Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "unread_only": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, only unread notifications are returned.",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 30,
                },
                "account": account_prop(true),
            },
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github",
            "notifications",
            "inbox",
            "mentions",
            "unread",
            "alerts",
            "activity",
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
        let limit = parse_limit(&args, &self.client.cfg, 30);
        let unread_only = args
            .get("unread_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut query = vec![("per_page".to_string(), limit.to_string())];
        if !unread_only {
            // `all=true` includes read notifications; the default
            // (absent) is unread-only, so we only pass `all` when
            // the caller wants everything.
            query.push(("all".to_string(), "true".to_string()));
        }
        let account_arg = parse_account_arg(&args);
        if account_arg.as_deref() == Some(nagent_github::ALL_ACCOUNTS) {
            return self.invoke_all(ctx, &args, query, limit, unread_only).await;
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
            ("/notifications", query),
            move |raw, _cfg| {
                let notifications: Vec<Value> = raw
                    .as_array()
                    .map(|arr| arr.iter().map(project_notification).collect())
                    .unwrap_or_default();
                json!({
                    "ok": true,
                    "data": {
                        "account": name,
                        "unread_only": unread_only,
                        "count": notifications.len(),
                        "notifications": notifications,
                    }
                })
            },
        )
        .await
    }
}

impl ListNotificationsAgent {
    /// `account: "all"` — merged notification list across every
    /// configured account: items tagged `"account"`, deduped by
    /// upstream `id`, sorted by `updated_at` desc; per-account
    /// failures collected in `account_errors`.
    async fn invoke_all(
        &self,
        ctx: &UserContext,
        args: &Value,
        query: Vec<(String, String)>,
        limit: usize,
        unread_only: bool,
    ) -> Result<String, AgentError> {
        let client = self.client.clone();
        let call = move |acc: super::Account| {
            let client = client.clone();
            let query = query.clone();
            async move {
                let raw = client
                    .get_with_account(&acc, "/notifications", &query)
                    .await?;
                let items: Vec<Value> = raw
                    .as_array()
                    .map(|arr| arr.iter().map(project_notification).collect())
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
            "updated_at",
            call,
        )
        .await?;
        let out = json!({
            "ok": true,
            "data": {
                "account": "all",
                "unread_only": unread_only,
                "count": merged.len(),
                "notifications": merged,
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
    fn project_notification_flattens_subject_and_repo() {
        let raw = json!({
            "id": "1",
            "reason": "mention",
            "unread": true,
            "subject": {
                "type": "PullRequest",
                "title": "fix the widget",
                "url": "https://api.github.com/repos/octo/hello/pulls/7",
            },
            "repository": {
                "full_name": "octo/hello",
                "html_url": "https://github.com/octo/hello",
            },
            "updated_at": "2026-11-25T10:00:00Z",
        });
        let p = project_notification(&raw);
        assert_eq!(p["subject_type"], "PullRequest");
        assert_eq!(p["subject_title"], "fix the widget");
        assert_eq!(p["repository"], "octo/hello");
        assert_eq!(p["unread"], true);
        // The surfaced link must be the browser one, never the API
        // URL — a report citing it has to open in a browser.
        assert_eq!(
            p["subject_html_url"],
            "https://github.com/octo/hello/pull/7"
        );
    }

    #[test]
    fn subject_browser_url_maps_kinds_and_degrades() {
        let notif = |url: &str| {
            json!({
                "subject": {"url": url},
                "repository": {"html_url": "https://github.com/octo/hello"},
            })
        };
        assert_eq!(
            subject_browser_url(&notif("https://api.github.com/repos/octo/hello/issues/3"))
                .as_deref(),
            Some("https://github.com/octo/hello/issues/3")
        );
        assert_eq!(
            subject_browser_url(&notif(
                "https://api.github.com/repos/octo/hello/commits/abc123"
            ))
            .as_deref(),
            Some("https://github.com/octo/hello/commit/abc123")
        );
        // A release id cannot be turned back into its tag from the
        // notification alone — degrade to the releases index, never
        // to the API link.
        assert_eq!(
            subject_browser_url(&notif(
                "https://api.github.com/repos/octo/hello/releases/99"
            ))
            .as_deref(),
            Some("https://github.com/octo/hello/releases")
        );
        // Custom base_url (GHE-style): the repo html_url anchors the
        // conversion, so the API host is irrelevant.
        let ghe = json!({
            "subject": {"url": "https://ghe.example.com/api/v3/repos/octo/hello/pulls/7"},
            "repository": {"html_url": "https://ghe.example.com/octo/hello"},
        });
        assert_eq!(
            subject_browser_url(&ghe).as_deref(),
            Some("https://ghe.example.com/octo/hello/pull/7")
        );
        // Unmappable subject path or missing repository → None.
        assert_eq!(
            subject_browser_url(&notif("https://api.github.com/other/thing")).as_deref(),
            None
        );
        let no_repo = json!({
            "subject": {"url": "https://api.github.com/repos/octo/hello/pulls/7"},
        });
        assert_eq!(subject_browser_url(&no_repo).as_deref(), None);
    }
}
