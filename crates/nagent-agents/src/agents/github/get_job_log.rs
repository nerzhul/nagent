//! `github_get_job_log` — `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs`.
//! GitHub answers `302` with a signed log URL; the shared reqwest
//! pool follows it (default `limited(10)` redirect policy) and the
//! final body is the raw job log, capped at
//! `[agents.github].max_body_bytes`. Plan 1796022909851 gap G2.
//! Read-only; the token needs the `actions:read` scope.

use async_trait::async_trait;
use serde_json::{Value, json};

use super::client::GithubClient;
use super::{
    account_prop, confirm_reason_for, parse_account_arg, parse_repo, resolve_repo_account, run_text,
};
use crate::agents::{Agent, AgentError, UserContext};

/// Parse the `job_id` argument: a positive integer. The value is
/// rendered into the URL path, and a `u64` renders as pure digits,
/// so no path traversal is possible once parsed.
fn parse_job_id(args: &Value) -> Result<u64, AgentError> {
    args.get("job_id")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            AgentError::InvalidArguments(
                "`job_id` is required and must be a positive integer".into(),
            )
        })
}

pub struct GetJobLogAgent {
    client: GithubClient,
}

impl GetJobLogAgent {
    pub fn new(client: GithubClient) -> Self {
        Self { client }
    }
}

crate::agents::agent_descriptor!(
    GetJobLogAgent,
    "github_get_job_log",
    "github-agent",
    |cfgs, pool| {
        Ok(Box::new(GetJobLogAgent::new(
            crate::agents::github::GithubClient::new(cfgs.github.clone(), pool.public()),
        )))
    }
);

#[async_trait]
impl Agent for GetJobLogAgent {
    fn name(&self) -> &str {
        "github_get_job_log"
    }

    fn description(&self) -> &str {
        "Fetch the raw log of one GitHub Actions job \
         (`GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs` — GitHub answers \
         `302` to a short-lived signed URL which the client follows; the body is the \
         plain-text log, capped at [agents.github].max_body_bytes with a `truncated` \
         flag). Use it together with `github_list_workflow_runs` to read a failed \
         step's output. Args: `repo` (`\\\"owner/repo\\\"`), `job_id` (positive \
         integer), `account?` (a name from `github_list_accounts` or `\\\"default\\\"`; \
         omit to auto-resolve the account that can read the repo). Needs the \
         `actions:read` scope on the token. Read-only."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "repo": {
                    "type": "string",
                    "description": "Repository as `\\\"owner/repo\\\"`.",
                },
                "job_id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Workflow job id (from the run's jobs, e.g. via the run's html_url page or the API).",
                },
                "account": account_prop(false),
            },
            "required": ["repo", "job_id"],
            "additionalProperties": false,
        })
    }

    fn keywords(&self) -> &'static [&'static str] {
        &[
            "github", "ci", "actions", "job", "log", "logs", "trace", "build", "failure", "error",
            "get",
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
        // Validate before any network call (lands in the URL path).
        let job_id = parse_job_id(&args)?;
        let account = resolve_repo_account(
            &self.client,
            ctx,
            &full,
            parse_account_arg(&args).as_deref(),
        )
        .await?;
        let account_name = account.name.clone();
        let path = format!("/repos/{owner}/{repo}/actions/jobs/{job_id}/logs");
        run_text(
            &self.client,
            ctx,
            &account,
            self.name(),
            &args,
            (path.as_str(), Vec::new(), nagent_github::ACCEPT_JSON),
            move |text, cfg| {
                let cap = cfg.max_body_bytes;
                json!({
                    "ok": true,
                    "data": {
                        "account": account_name,
                        "repo": full,
                        "job_id": job_id,
                        "truncated": text.len() > cap,
                        "log": nagent_github::truncate(text, cap),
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
        if path == "/repos/octo/hello/actions/jobs/555/logs" {
            // The API answers 302 to a short-lived signed log URL;
            // reqwest's default redirect policy follows it.
            return (
                302,
                "Found",
                vec![("location", "/signed/log-555".to_string())],
                String::new(),
            );
        }
        if path == "/signed/log-555" {
            return (
                200,
                "OK",
                vec![],
                "step 1 ok\nstep 2 FAILED\nerror: boom\n".to_string(),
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
        let agent = GetJobLogAgent::new(GithubClient::new(
            crate::GithubAgentConfig::default(),
            reqwest::Client::new(),
        ));
        assert_eq!(agent.name(), "github_get_job_log");
    }

    #[test]
    fn job_id_validation() {
        assert_eq!(parse_job_id(&json!({"job_id": 555})).unwrap(), 555);
        assert!(parse_job_id(&json!({"job_id": 0})).is_err());
        assert!(parse_job_id(&json!({"job_id": -1})).is_err());
        assert!(parse_job_id(&json!({"job_id": "abc"})).is_err());
        assert!(parse_job_id(&json!({"job_id": "../x"})).is_err());
        assert!(parse_job_id(&json!({})).is_err());
    }

    #[tokio::test]
    async fn invoke_follows_redirect_and_caps_output() {
        let fx = MiniFx::start().await;
        let mut cfg = test_cfg(fx.base_url());
        cfg.max_body_bytes = 8;
        let client = GithubClient::new(cfg, reqwest::Client::new());
        let ctx = test_ctx();
        let agent = GetJobLogAgent::new(client);
        let out = agent
            .invoke(&ctx, json!({"repo": "octo/hello", "job_id": 555}))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true);
        let data = &parsed["data"];
        assert_eq!(data["job_id"], 555);
        assert_eq!(data["repo"], "octo/hello");
        assert_eq!(data["truncated"], true);
        assert!(
            data["log"].as_str().unwrap().ends_with("…[truncated]"),
            "log must be capped at max_body_bytes: {}",
            data["log"]
        );
        let reqs = fx.requests();
        assert!(
            reqs.iter().any(|p| p.contains("/actions/jobs/555/logs")),
            "the API endpoint must be requested"
        );
        assert!(
            reqs.iter().any(|p| p.contains("/signed/log-555")),
            "the 302 target (signed log URL) must be followed"
        );
    }

    #[tokio::test]
    async fn invoke_rejects_invalid_job_id_before_network() {
        let fx = MiniFx::start().await;
        let client = GithubClient::new(test_cfg(fx.base_url()), reqwest::Client::new());
        let ctx = test_ctx();
        let agent = GetJobLogAgent::new(client);
        for args in [
            json!({"repo": "octo/hello", "job_id": 0}),
            json!({"repo": "octo/hello", "job_id": "../x"}),
            json!({"repo": "octo/hello"}),
        ] {
            let err = agent.invoke(&ctx, args).await.unwrap_err();
            assert!(matches!(err, AgentError::InvalidArguments(_)));
        }
        assert!(fx.requests().is_empty());
    }
}
