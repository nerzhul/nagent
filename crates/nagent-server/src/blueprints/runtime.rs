//! Server-side [`nagent_blueprints::Runtime`] implementation (plan
//! 1796228370881 §3): the `input.github_pr` / `input.shortcut_story`
//! providers resolve the caller's vault credentials exactly like the
//! pure-API dashboard endpoints, and `run_llm` resolves the
//! `provider/model` full id through [`crate::llm::resolve`] so a
//! blueprint node uses the same provider routing as the chat proxy.
//!
//! Credentials stay inside `SecretString`s and never enter an error
//! string, a log line or an audit row (AGENTS.md §6).

use std::sync::Arc;

use async_trait::async_trait;
use nagent_blueprints::{
    LlmRequest, Node, NodeCategory, NodeDescriptor, NodeOutput, RunCtx, Runtime, RuntimeError,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::credentials::crypto::decrypt_row;
use crate::credentials::CredentialsKey;
use crate::state::{AuthState, LlmState};

pub struct ServerRuntime {
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub github_cfg: nagent_github::GithubConfig,
    pub shortcut_cfg: nagent_shortcut::ShortcutConfig,
    pub http: reqwest::Client,
    pub llm: Option<LlmState>,
    pub auth: Option<AuthState>,
}

impl std::fmt::Debug for ServerRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerRuntime")
            .field("github_cfg", &self.github_cfg)
            .field("shortcut_cfg", &self.shortcut_cfg)
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Read + decrypt one vault row of `service`.`field`. `Ok(None)` when
/// absent; the plaintext never leaves the returned `SecretString`
/// (AGENTS.md §6).
async fn vault_field(
    store: &nagent_db::Db,
    key: &CredentialsKey,
    user_id: Uuid,
    service: &str,
    field: &str,
) -> Result<Option<SecretString>, RuntimeError> {
    let row = store
        .for_user(user_id)
        .credentials()
        .fetch(service, field)
        .await
        .map_err(|e| RuntimeError::Failed(format!("vault read failed: {e}")))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let plaintext = decrypt_row(key, &row)
        .map_err(|e| RuntimeError::Failed(format!("vault decrypt failed: {e}")))?;
    Ok(Some(plaintext))
}

/// Every configured GitHub account as `(name, token)`, `default`
/// first (the `personal_access_token` vault row), then the parsed
/// `accounts` blob (plan 1795793328177).
async fn github_accounts(
    rt: &ServerRuntime,
    user_id: Uuid,
) -> Result<Vec<(String, SecretString)>, RuntimeError> {
    let mut out: Vec<(String, SecretString)> = Vec::new();
    if let Some(pat) = vault_field(
        &rt.store,
        &rt.key,
        user_id,
        "github",
        "personal_access_token",
    )
    .await?
    {
        out.push((nagent_github::DEFAULT_ACCOUNT_NAME.to_string(), pat));
    }
    if let Some(blob) = vault_field(&rt.store, &rt.key, user_id, "github", "accounts").await? {
        let defs = nagent_github::parse_accounts(blob.expose_secret(), rt.github_cfg.max_accounts)
            .map_err(|e| RuntimeError::Failed(format!("bad `github.accounts` vault field: {e}")))?;
        for def in defs {
            out.push((def.name, def.token));
        }
    }
    if out.is_empty() {
        return Err(RuntimeError::Failed(
            "the GitHub integration is not configured; save a token in Settings → Integrations → GitHub first"
                .into(),
        ));
    }
    Ok(out)
}

/// The caller's Shortcut credential: OAuth `access_token` (Bearer)
/// preferred, else the classic `api_token` — same dual-mode
/// resolution as the dashboard endpoints.
async fn shortcut_auth(
    rt: &ServerRuntime,
    user_id: Uuid,
) -> Result<nagent_shortcut::ShortcutAuth, RuntimeError> {
    if let Some(access) =
        vault_field(&rt.store, &rt.key, user_id, "shortcut", "access_token").await?
    {
        if !access.expose_secret().trim().is_empty() {
            return Ok(nagent_shortcut::ShortcutAuth::Bearer(access));
        }
    }
    let api_token = vault_field(&rt.store, &rt.key, user_id, "shortcut", "api_token")
        .await?
        .ok_or_else(|| {
            RuntimeError::Failed(
                "the Shortcut integration is not configured; connect it in Settings → Integrations → Shortcut first"
                    .into(),
            )
        })?;
    Ok(nagent_shortcut::ShortcutAuth::ApiToken(api_token))
}

const PR_MODES: &[&str] = &[
    "detail", "diff", "files", "commits", "comments", "reviews", "ci",
];

/// Render one PR slice as markdown-ish text for the pipeline.
async fn fetch_github_pr(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let repo = config
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let (owner, repo_name) = nagent_github::valid_repo_full_name(repo).ok_or_else(|| {
        RuntimeError::Failed(format!("invalid `repo` `{repo}` (expected `owner/repo`)"))
    })?;
    let account_want = config
        .get("account")
        .and_then(Value::as_str)
        .unwrap_or(nagent_github::DEFAULT_ACCOUNT_NAME);
    let mode = config
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("detail");
    if !PR_MODES.contains(&mode) {
        return Err(RuntimeError::Failed(format!(
            "invalid `mode` `{mode}` (expected one of {})",
            PR_MODES.join(", ")
        )));
    }
    let accounts = github_accounts(rt, ctx.user_id).await?;
    let (account, token) = accounts
        .iter()
        .find(|(n, _)| n == account_want)
        .or_else(|| accounts.first())
        .ok_or_else(|| RuntimeError::Failed("no GitHub account available".into()))?;
    let account = account.clone();
    let token = token.clone();

    let client = nagent_github::GithubClient::new(rt.github_cfg.clone(), rt.http.clone());
    let number: u64 = match config.get("number") {
        Some(Value::String(s)) if s.trim() == "latest" => {
            let pulls = client
                .get_tracked(
                    &token,
                    ctx.user_id,
                    &account,
                    &format!("/repos/{owner}/{repo_name}/pulls"),
                    &[
                        ("state".into(), "open".into()),
                        ("sort".into(), "created".into()),
                        ("direction".into(), "desc".into()),
                        ("per_page".into(), "1".into()),
                    ],
                )
                .await
                .map_err(|e| RuntimeError::Failed(format!("github list pulls: {e}")))?;
            pulls
                .as_array()
                .and_then(|a| a.first())
                .and_then(|p| p.get("number"))
                .and_then(Value::as_u64)
                .ok_or_else(|| RuntimeError::Failed("no open PR found".into()))?
        }
        Some(v) => v.as_u64().ok_or_else(|| {
            RuntimeError::Failed("`number` must be a positive integer or \"latest\"".into())
        })?,
        None => {
            return Err(RuntimeError::Failed("`number` is required".into()));
        }
    };
    if number == 0 {
        return Err(RuntimeError::Failed("`number` must be positive".into()));
    }

    let q = nagent_github::PrQuery {
        client: &client,
        token: &token,
        user_id: ctx.user_id,
        account: &account,
        owner,
        repo: repo_name,
        number,
        refresh: false,
    };
    let (text, meta) = match mode {
        "detail" => {
            let detail = nagent_github::get_pr_detail(&q)
                .await
                .map_err(|e| RuntimeError::Failed(format!("github get pr: {e}")))?;
            (
                format!(
                    "# PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&detail).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "diff" => {
            let diff = client
                .get_text_with_accept(
                    &token,
                    &format!("/repos/{owner}/{repo_name}/pulls/{number}"),
                    &[],
                    "application/vnd.github.v3.diff",
                )
                .await
                .map_err(|e| RuntimeError::Failed(format!("github get diff: {e}")))?;
            (
                format!("# Diff of PR #{number} {owner}/{repo_name}\n\n```diff\n{diff}\n```"),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "files" => {
            let files = client
                .get_tracked(
                    &token,
                    ctx.user_id,
                    &account,
                    &format!("/repos/{owner}/{repo_name}/pulls/{number}/files"),
                    &[("per_page".into(), "100".into())],
                )
                .await
                .map_err(|e| RuntimeError::Failed(format!("github list files: {e}")))?;
            let cap = rt.github_cfg.max_body_bytes;
            let items: Vec<Value> = files
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|f| nagent_github::project::project_file_change(&f, cap))
                .collect();
            (
                format!(
                    "# Files of PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&items).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "commits" => {
            let commits = client
                .get_tracked(
                    &token,
                    ctx.user_id,
                    &account,
                    &format!("/repos/{owner}/{repo_name}/pulls/{number}/commits"),
                    &[("per_page".into(), "100".into())],
                )
                .await
                .map_err(|e| RuntimeError::Failed(format!("github list commits: {e}")))?;
            let items: Vec<Value> = commits
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|c| nagent_github::project::project_pr_commit(&c))
                .collect();
            (
                format!(
                    "# Commits of PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&items).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "comments" => {
            let comments = nagent_github::list_pr_issue_comments(&q)
                .await
                .map_err(|e| RuntimeError::Failed(format!("github list comments: {e}")))?;
            (
                format!(
                    "# Comments of PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&comments).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "reviews" => {
            let reviews = client
                .get_tracked(
                    &token,
                    ctx.user_id,
                    &account,
                    &format!("/repos/{owner}/{repo_name}/pulls/{number}/reviews"),
                    &[("per_page".into(), "100".into())],
                )
                .await
                .map_err(|e| RuntimeError::Failed(format!("github list reviews: {e}")))?;
            let cap = rt.github_cfg.max_body_bytes;
            let items: Vec<Value> = reviews
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|r| nagent_github::project::project_review(&r, cap))
                .collect();
            (
                format!(
                    "# Reviews of PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&items).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        "ci" => {
            let ci = nagent_github::pr_ci_status(&q)
                .await
                .map_err(|e| RuntimeError::Failed(format!("github ci status: {e}")))?;
            (
                format!(
                    "# CI of PR #{number} {owner}/{repo_name}\n\n{}",
                    serde_json::to_string_pretty(&ci).unwrap_or_default()
                ),
                json!({ "mode": mode, "repo": repo, "number": number, "account": account }),
            )
        }
        _ => unreachable!("mode validated above"),
    };
    Ok(NodeOutput { text, meta })
}

const STORY_MODES: &[&str] = &["detail", "comments", "search"];

async fn fetch_shortcut_story(
    rt: &ServerRuntime,
    ctx: &RunCtx,
    config: &Value,
) -> Result<NodeOutput, RuntimeError> {
    let mode = config
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("detail");
    if !STORY_MODES.contains(&mode) {
        return Err(RuntimeError::Failed(format!(
            "invalid `mode` `{mode}` (expected one of {})",
            STORY_MODES.join(", ")
        )));
    }
    let auth = shortcut_auth(rt, ctx.user_id).await?;
    let client = nagent_shortcut::ShortcutClient::new(rt.shortcut_cfg.clone(), rt.http.clone());
    let (text, meta) =
        match mode {
            "search" => {
                let query = config.get("query").and_then(Value::as_str).unwrap_or("");
                if query.trim().is_empty() {
                    return Err(RuntimeError::Failed(
                        "`query` is required in search mode".into(),
                    ));
                }
                let limit = config
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|v| v.clamp(1, 100) as usize)
                    .unwrap_or(10);
                let hits = nagent_shortcut::list_stories(&client, &auth, ctx.user_id, query, limit)
                    .await
                    .map_err(|e| RuntimeError::Failed(format!("shortcut search: {e}")))?;
                (
                    format!(
                        "# Shortcut stories matching `{query}`\n\n{}",
                        serde_json::to_string_pretty(&hits).unwrap_or_default()
                    ),
                    json!({ "mode": mode, "query": query, "limit": limit }),
                )
            }
            "comments" => {
                let id = config.get("id").and_then(Value::as_u64).ok_or_else(|| {
                    RuntimeError::Failed("`id` is required in comments mode".into())
                })?;
                let comments = client
                    .get(&auth, &format!("/stories/{id}/comments"), &[])
                    .await
                    .map_err(|e| RuntimeError::Failed(format!("shortcut story comments: {e}")))?;
                (
                    format!(
                        "# Comments of story sc-{id}\n\n{}",
                        serde_json::to_string_pretty(&comments).unwrap_or_default()
                    ),
                    json!({ "mode": mode, "id": id }),
                )
            }
            _ => {
                let id = config.get("id").and_then(Value::as_u64).ok_or_else(|| {
                    RuntimeError::Failed("`id` is required in detail mode".into())
                })?;
                let detail = nagent_shortcut::get_story_detail(&client, &auth, ctx.user_id, id)
                    .await
                    .map_err(|e| RuntimeError::Failed(format!("shortcut get story: {e}")))?;
                (
                    format!(
                        "# Story sc-{id}\n\n{}",
                        serde_json::to_string_pretty(&detail).unwrap_or_default()
                    ),
                    json!({ "mode": mode, "id": id }),
                )
            }
        };
    Ok(NodeOutput { text, meta })
}

#[async_trait]
impl Runtime for ServerRuntime {
    fn extra_node_descriptors(&self) -> Vec<NodeDescriptor> {
        vec![
            NodeDescriptor {
                type_id: "input.github_pr".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                has_output: true,
                hint: "Fetch a GitHub PR (detail/diff/files/commits/comments/reviews/ci) from your configured account".into(),
            },
            NodeDescriptor {
                type_id: "input.shortcut_story".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                has_output: true,
                hint: "Fetch a Shortcut story (detail/comments) or search stories".into(),
            },
        ]
    }

    async fn run_input(
        &self,
        provider: &str,
        node: &Node,
        ctx: &RunCtx,
    ) -> Result<NodeOutput, RuntimeError> {
        match provider {
            "github_pr" => fetch_github_pr(self, ctx, &node.config).await,
            "shortcut_story" => fetch_shortcut_story(self, ctx, &node.config).await,
            other => Err(RuntimeError::Failed(format!(
                "unknown input provider `input.{other}`"
            ))),
        }
    }

    async fn run_llm(&self, req: LlmRequest, ctx: &RunCtx) -> Result<NodeOutput, RuntimeError> {
        let Some(llm) = self.llm.as_ref() else {
            return Err(RuntimeError::Failed("the LLM proxy is disabled".into()));
        };
        let headers = axum::http::HeaderMap::new();
        let resolved = crate::llm::resolve::resolve_upstream(
            Some(llm),
            self.auth.as_ref(),
            Some(ctx.user_id),
            &headers,
            Some(req.model.clone()),
        )
        .await
        .map_err(|e| RuntimeError::Failed(format!("provider resolution: {e}")))?;
        let cfg = resolved.cfg.clone();
        let model = resolved.model.clone();

        let mut body = json!({
            "model": model,
            "messages": build_messages(&req),
            "stream": false,
        });
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(m) = req.max_tokens {
            body["max_tokens"] = json!(m);
        }
        crate::llm::provider::adapt_request_body(&mut body, &cfg);

        let url = crate::llm::anthropic::request_url(&cfg);
        let mut headers_out = reqwest::header::HeaderMap::new();
        headers_out.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        for (name, value) in crate::llm::anthropic::auth_headers(&cfg) {
            headers_out.insert(name, value);
        }
        let resp = llm
            .client
            .http
            .post(&url)
            .headers(headers_out)
            .timeout(cfg.request_timeout)
            .json(&body)
            .send()
            .await
            .map_err(|e| RuntimeError::Failed(format!("upstream llm call: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| RuntimeError::Failed(format!("upstream llm body: {e}")))?;
        if !status.is_success() {
            // The upstream's own reply text is safe to surface; the
            // request (and its key) is not (AGENTS.md §6).
            return Err(RuntimeError::Failed(format!(
                "upstream llm error (HTTP {status}): {}",
                truncate_str(&text, 500)
            )));
        }
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| RuntimeError::Failed(format!("upstream llm json: {e}")))?;
        let content = parsed
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let usage = parsed.pointer("/usage").cloned().unwrap_or(Value::Null);
        Ok(NodeOutput {
            text: content,
            meta: json!({ "provider": resolved.provider_id, "model": model, "usage": usage }),
        })
    }
}

fn build_messages(req: &LlmRequest) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &req.system {
        if !system.trim().is_empty() {
            messages.push(json!({ "role": "system", "content": system }));
        }
    }
    messages.push(json!({ "role": "user", "content": req.user }));
    Value::Array(messages)
}

fn truncate_str(s: &str, cap: usize) -> String {
    if s.len() <= cap {
        s.to_string()
    } else {
        format!("{}…", &s[..cap])
    }
}
