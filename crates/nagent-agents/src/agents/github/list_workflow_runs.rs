//! `github_list_workflow_runs` — `GET /repos/{owner}/{repo}/actions/runs`
//! (or `GET /repos/{owner}/{repo}/actions/workflows/{workflow_id}/runs`).
//! Plan 1796022909851 gap G2: CI observability for the autonomous dev
//! loop. Read-only; the token needs the `actions:read` scope.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_enum, parse_git_ref, parse_limit,
    parse_repo, resolve_repo_account, run,
};
use crate::agents::{Agent, AgentError, UserContext};

/// Allowed values for the `status` filter. The API accepts run
/// statuses and conclusions in the same query parameter.
const STATUSES: &[&str] = &[
    "queued",
    "in_progress",
    "completed",
    "waiting",
    "requested",
    "pending",
    "success",
    "failure",
    "cancelled",
    "skipped",
    "timed_out",
    "action_required",
    "neutral",
    "stale",
];

/// Validate the optional `workflow_id` argument, which lands in
/// the URL path: a positive integer id, or a workflow file name
/// (alphanumeric + `-` `_` `.`, no `/`, ≤ 128 chars).
fn parse_workflow_id(args: &Value) -> Result<Option<String>, AgentError> {
    let Some(raw) = args
        .get("workflow_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
    else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let ok = match raw.parse::<u64>() {
        Ok(n) => n > 0,
        Err(_) => {
            raw.len() <= 128
                && raw
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        }
    };
    if !ok {
        return Err(AgentError::InvalidArguments(format!(
            "`workflow_id` must be a workflow file name or a positive integer id, got `{raw}`"
        )));
    }
    Ok(Some(raw.to_string()))
}

/// Validate the optional `event` argument (it lands in the
/// form-encoded query string): conservative charset, ≤ 64 chars.
fn parse_event(args: &Value) -> Result<Option<String>, AgentError> {
    let Some(raw) = args.get("event").and_then(|v| v.as_str()).map(str::trim) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let ok = raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        return Err(AgentError::InvalidArguments(format!(
            "`event` is not a valid event name: `{raw}` (allowed: alphanumeric, `-`, `_`, `.`)"
        )));
    }
    Ok(Some(raw.to_string()))
}

pub struct ListWorkflowRunsAgent {
    client: GithubClient,
}

impl ListWorkflowRunsAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    ListWorkflowRunsAgent,
    "github_list_workflow_runs",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(ListWorkflowRunsAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for ListWorkflowRunsAgent {
    fn name(&self) -> &str {
        "github_list_workflow_runs"
    }

    fn description(&self) -> &str {
        "List GitHub Actions workflow runs of a repository \
         (`GET /repos/{owner}/{repo}/actions/runs`, or the workflow-scoped \
         `/actions/workflows/{workflow_id}/runs`). Args: `repo` (`\\\"owner/repo\\\"`), \
         `workflow_id?` (workflow file name like `ci.yml`, or numeric id), `branch?`, \
         `event?` (e.g. `push`, `pull_request`), `status?` (run status or conclusion: \
         `queued`, `in_progress`, `completed`, `success`, `failure`, `cancelled`, …), \
         `limit?` (default 20, server cap 100), `account?` (a name from \
         `github_list_accounts` or `\\\"default\\\"`; omit to auto-resolve the account \
         that can read the repo). Each run carries id, name, branch, head sha, status, \
         conclusion, event, run number, timestamps and html_url. Needs the `actions:read` \
         scope on the token. Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\\\"owner/repo\\\"`.",
                },
                "workflow_id": {
                    "type": ["string", "integer"],
                    "description": "Optional: workflow file name (e.g. `ci.yml`) or numeric workflow id — scopes the list to that workflow.",
                },
                "branch": {
                    "type": "string",
                    "description": "Optional: only runs for this branch/ref.",
                },
                "event": {
                    "type": "string",
                    "description": "Optional: only runs triggered by this event (e.g. `push`, `pull_request`).",
                },
                "status": {
                    "type": "string",
                    "enum": STATUSES,
                    "description": "Optional: run status or conclusion filter (`completed`, `failure`, `success`, …).",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 20,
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
            "ci",
            "workflow",
            "actions",
            "runs",
            "build",
            "status",
            "failure",
            "success",
            "conclusion",
            "pipeline",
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
        // Every argument is validated BEFORE any network call —
        // the values land in the URL (path or query), and the
        // account-resolution probe below is itself a network call.
        let limit = parse_limit(&args, &self.client.cfg, 20);
        let branch = parse_git_ref(&args, "branch")?;
        let event = parse_event(&args)?;
        let status = if args.get("status").is_some() {
            Some(parse_enum(&args, "status", STATUSES, "completed")?)
        } else {
            None
        };
        let workflow_id = parse_workflow_id(&args)?;
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let account_name = account.name.clone();
        let mut query = vec![("per_page".to_string(), limit.to_string())];
        if let Some(branch) = branch {
            query.push(("branch".to_string(), branch));
        }
        if let Some(event) = event {
            query.push(("event".to_string(), event));
        }
        if let Some(status) = status {
            query.push(("status".to_string(), status));
        }
        let path = match &workflow_id {
            Some(wid) => format!("/repos/{owner}/{repo}/actions/workflows/{wid}/runs"),
            None => format!("/repos/{owner}/{repo}/actions/runs"),
        };
        run(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), query),
            move |raw, cfg| {
                let runs_arr = raw
                    .get("workflow_runs")
                    .and_then(|w| w.as_array())
                    .cloned()
                    .unwrap_or_default();
                let runs: Vec<Value> = runs_arr
                    .iter()
                    .map(|r| nagent_github::project_workflow_run(r, cfg.max_body_bytes))
                    .collect();
                json!({
                    "ok": true,
                    "data": {
                        "account": account_name,
                        "repo": full,
                        "total_count": raw.get("total_count"),
                        "count": runs.len(),
                        "runs": runs,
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
    use crate::ServiceRegistry;
    use crate::agents::{Agent, SecretSource};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TEST_TOKEN: &str = "ghp_test_token_0123456789abcdef";

    struct StaticSecrets;

    #[async_trait::async_trait]
    impl SecretSource for StaticSecrets {
        async fn fetch(
            &self,
            _user_id: uuid::Uuid,
            service: &str,
            field: &str,
        ) -> Result<Option<secrecy::SecretString>, AgentError> {
            if service == "github" && field == "personal_access_token" {
                Ok(Some(secrecy::SecretString::from(TEST_TOKEN)))
            } else {
                Ok(None)
            }
        }
    }

    fn test_ctx() -> UserContext {
        UserContext::new(
            uuid::Uuid::new_v4(),
            Arc::new(ServiceRegistry::empty()),
            Arc::new(StaticSecrets),
        )
    }

    fn test_cfg(base_url: String) -> crate::GithubAgentConfig {
        crate::GithubAgentConfig {
            base_url,
            allowlist: vec!["127.0.0.1".to_string()],
            timeout_ms: 5_000,
            ..Default::default()
        }
    }

    struct MiniFx {
        addr: SocketAddr,
        requests: Arc<Mutex<Vec<String>>>,
        _task: tokio::task::JoinHandle<()>,
    }

    impl MiniFx {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let reqs = requests.clone();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let reqs = reqs.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 4096];
                        loop {
                            match sock.read(&mut chunk).await {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        let line = text.lines().next().unwrap_or("").to_string();
                        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                        reqs.lock().unwrap().push(path.clone());
                        let (status, reason, extra, body) = route(&path);
                        let mut resp = format!(
                            "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in extra {
                            resp.push_str(&format!("{k}: {v}\r\n"));
                        }
                        resp.push_str("\r\n");
                        resp.push_str(&body);
                        let _ = sock.write_all(resp.as_bytes()).await;
                        let _ = sock.shutdown().await;
                    });
                }
            });
            Self {
                addr,
                requests,
                _task: task,
            }
        }

        fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    fn route(path: &str) -> (u16, &'static str, Vec<(&'static str, String)>, String) {
        let j = |v: Value| v.to_string();
        if path.starts_with("/repos/octo/hello/actions/workflows/") {
            return (
                200,
                "OK",
                vec![],
                j(json!({"total_count": 1, "workflow_runs": [
                    {"id": 202, "name": "Nightly", "status": "completed", "conclusion": "success", "html_url": "https://x/202"}
                ]})),
            );
        }
        if path.starts_with("/repos/octo/hello/actions/runs") {
            return (
                200,
                "OK",
                vec![],
                j(json!({
                    "total_count": 1,
                    "workflow_runs": [{
                        "id": 101, "run_id": 101, "name": "CI", "head_branch": "feature/x",
                        "head_sha": "abc123", "status": "completed", "conclusion": "failure",
                        "run_number": 42, "run_attempt": 1, "event": "push", "workflow_id": 7,
                        "actor": {"login": "octo"},
                        "run_started_at": "2026-01-04T00:00:00Z",
                        "created_at": "2026-01-04T00:00:00Z",
                        "updated_at": "2026-01-04T01:00:00Z",
                        "html_url": "https://github.com/octo/hello/actions/runs/101"
                    }]
                })),
            );
        }
        if path == "/repos/octo/hello" {
            return (
                200,
                "OK",
                vec![],
                j(json!({"id": 1, "full_name": "octo/hello"})),
            );
        }
        (404, "Not Found", vec![], j(json!({"message": "Not Found"})))
    }

    #[test]
    fn name_is_stable() {
        let agent = ListWorkflowRunsAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_list_workflow_runs");
    }

    #[test]
    fn workflow_id_validation() {
        assert_eq!(parse_workflow_id(&json!({})).unwrap(), None);
        assert_eq!(
            parse_workflow_id(&json!({"workflow_id": "ci.yml"})).unwrap(),
            Some("ci.yml".to_string())
        );
        assert_eq!(
            parse_workflow_id(&json!({"workflow_id": "42"})).unwrap(),
            Some("42".to_string())
        );
        assert!(parse_workflow_id(&json!({"workflow_id": "0"})).is_err());
        assert!(parse_workflow_id(&json!({"workflow_id": "../evil"})).is_err());
        assert!(parse_workflow_id(&json!({"workflow_id": "a/b"})).is_err());
    }

    #[tokio::test]
    async fn invoke_projects_runs_and_sends_filters() {
        let fx = MiniFx::start().await;
        let client = GithubClient::new(test_cfg(fx.base_url()), reqwest::Client::new());
        let ctx = test_ctx();
        let agent = ListWorkflowRunsAgent::new(client);
        let out = agent
            .invoke(
                &ctx,
                json!({"repo": "octo/hello", "status": "failure", "limit": 20}),
            )
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true);
        let data = &parsed["data"];
        assert_eq!(data["repo"], "octo/hello");
        assert_eq!(data["total_count"], 1);
        assert_eq!(data["count"], 1);
        assert_eq!(data["runs"][0]["id"], 101);
        assert_eq!(data["runs"][0]["conclusion"], "failure");
        assert_eq!(data["runs"][0]["actor"], "octo");
        let reqs = fx.requests();
        let runs_req = reqs
            .iter()
            .find(|p| p.contains("/actions/runs"))
            .expect("a request hit the runs endpoint");
        assert!(runs_req.contains("status=failure"));
        assert!(runs_req.contains("per_page=20"));

        // Same args again → served from the two-tier cache, no new
        // upstream request.
        let before = fx.requests().len();
        let out2 = agent
            .invoke(
                &ctx,
                json!({"repo": "octo/hello", "status": "failure", "limit": 20}),
            )
            .await
            .unwrap();
        assert_eq!(out2, out);
        assert_eq!(fx.requests().len(), before, "cache hit must not re-fetch");
    }

    #[tokio::test]
    async fn invoke_with_workflow_id_uses_workflow_scoped_path() {
        let fx = MiniFx::start().await;
        let client = GithubClient::new(test_cfg(fx.base_url()), reqwest::Client::new());
        let ctx = test_ctx();
        let agent = ListWorkflowRunsAgent::new(client);
        let out = agent
            .invoke(&ctx, json!({"repo": "octo/hello", "workflow_id": "ci.yml"}))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["data"]["count"], 1);
        assert!(
            fx.requests()
                .iter()
                .any(|p| p.contains("/actions/workflows/ci.yml/runs"))
        );
    }

    #[tokio::test]
    async fn invoke_rejects_bad_filter_values_before_network() {
        let fx = MiniFx::start().await;
        let client = GithubClient::new(test_cfg(fx.base_url()), reqwest::Client::new());
        let ctx = test_ctx();
        let agent = ListWorkflowRunsAgent::new(client);
        for args in [
            json!({"repo": "octo/hello", "status": "bogus"}),
            json!({"repo": "octo/hello", "workflow_id": "../evil"}),
            json!({"repo": "octo/hello", "event": "push; rm -rf"}),
            json!({"repo": "octo/hello", "branch": "../etc"}),
        ] {
            let err = agent.invoke(&ctx, args).await.unwrap_err();
            assert!(
                matches!(err, AgentError::InvalidArguments(_)),
                "expected InvalidArguments, got {err:?}"
            );
        }
        assert!(
            fx.requests().is_empty(),
            "invalid filter values must be rejected before any network call"
        );
    }
}
