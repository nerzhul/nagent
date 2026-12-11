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
use serde_json::{Value, json};
use uuid::Uuid;

use crate::credentials::CredentialsKey;
use crate::credentials::crypto::decrypt_row;
use crate::state::{AuthState, LlmState};

pub struct ServerRuntime {
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub github_cfg: nagent_github::GithubConfig,
    pub shortcut_cfg: nagent_shortcut::ShortcutConfig,
    pub http: reqwest::Client,
    pub llm: Option<LlmState>,
    pub auth: Option<AuthState>,
    /// v2 `tool.*` nodes: the agent registry to resolve names against
    /// plus the pieces needed to build a per-run `UserContext`
    /// (plan 1796658886857 §4.2 P1-2).
    pub agents: nagent_agents::AgentRegistry,
    pub services: Arc<nagent_agents::ServiceRegistry>,
    pub resolver: Option<Arc<crate::credentials::CredentialResolver>>,
    /// Parked-approval wake-up channel shared with the approve/deny
    /// routes via `BlueprintsState.approvals`.
    pub approvals: Arc<super::approvals::RunApprovalRegistry>,
    /// Allowlist of agents exposed as `tool.<agent>` nodes
    /// (`[blueprints].tool_agents`); exact names or `prefix_*`.
    pub tool_agents: Vec<String>,
    /// Dev-sandbox subsystem state (plan 1796759253278) — used to
    /// build the per-run quota source when the run has a sandbox.
    pub sandboxes: Option<crate::sandboxes::SandboxesState>,
}

impl std::fmt::Debug for ServerRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerRuntime")
            .field("github_cfg", &self.github_cfg)
            .field("shortcut_cfg", &self.shortcut_cfg)
            .field("key", &"<redacted>")
            .field("agents", &self.agents.len())
            .field("tool_agents", &self.tool_agents)
            .finish_non_exhaustive()
    }
}

/// Whether `name` is allowlisted as a `tool.<name>` node (exact match
/// or `prefix_*` wildcard entry).
fn tool_agent_allowed(allowlist: &[String], name: &str) -> bool {
    allowlist.iter().any(|entry| {
        if let Some(prefix) = entry.strip_suffix('*') {
            name.starts_with(prefix)
        } else {
            entry == name
        }
    })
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
        && !access.expose_secret().trim().is_empty()
    {
        return Ok(nagent_shortcut::ShortcutAuth::Bearer(access));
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
        let mut descs = vec![
            NodeDescriptor {
                type_id: "input.github_pr".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                has_output: true,
                hint: "Fetch a GitHub PR (detail/diff/files/commits/comments/reviews/ci) from your configured account".into(),
                schema: None,
            },
            NodeDescriptor {
                type_id: "input.shortcut_story".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                has_output: true,
                hint: "Fetch a Shortcut story (detail/comments) or search stories".into(),
                schema: None,
            },
        ];
        // v2: one `tool.<agent>` descriptor per allowlisted agent that
        // is actually registered (feature-gated agents simply do not
        // appear when their cargo feature is off).
        for agent in self.agents.iter() {
            let name = agent.name();
            if tool_agent_allowed(&self.tool_agents, name) {
                // Keep the palette hint short enough for the sidebar;
                // the full description stays available on the agent
                // itself (`/v1/agents`) and in the LLM tool list.
                let desc = agent.description();
                let short = if desc.chars().count() <= 80 {
                    desc.to_string()
                } else {
                    let mut s: String = desc.chars().take(77).collect();
                    s.push_str("...");
                    s
                };
                descs.push(NodeDescriptor {
                    type_id: format!("tool.{name}"),
                    category: NodeCategory::Tool,
                    input_ports: vec!["input".into()],
                    has_output: true,
                    hint: format!("Run `{name}` mid-run — {short}"),
                    schema: Some(agent.parameters_schema()),
                });
            }
        }
        descs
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
        // Plan 1796759253278: ephemeral sandbox hint on the run's LLM
        // prompt when the task has a sandbox attached (same text as
        // the chat proxy's hint; never persisted — run prompts are
        // rebuilt per run from the graph).
        if let Some(root) = &ctx.sandbox_root {
            // Enumerate only the local_* tools actually registered in
            // this build (same contract as the chat proxy's hint).
            let registered_names: Vec<String> = self
                .agents
                .iter()
                .into_iter()
                .map(|a| a.name().to_string())
                .collect();
            let hint = crate::llm::prompt::build_sandbox_hint(root, &registered_names);
            crate::llm::prompt::inject_sandbox_hint(&mut body, &hint);
            // Plan 1797854520000 phase 2 (H2): compact detected project
            // maps of the sandbox's clones, so the LLM picks the right
            // `cwd` for `local_exec` without an extra call. Ephemeral
            // like the sandbox hint; fenced as repo-derived data.
            if let Some(sb) = &self.sandboxes {
                let maps = crate::sandboxes::project_map::maps_for_root_structs(
                    sb,
                    ctx.user_id,
                    root,
                    crate::sandboxes::project_map::MAX_INJECTED_MAPS,
                )
                .await
                .into_iter()
                .map(|(m, _)| m)
                .collect::<Vec<_>>();
                if !maps.is_empty() {
                    let hint = crate::llm::prompt::build_project_maps_hint(root, &maps);
                    crate::llm::prompt::inject_sandbox_hint(&mut body, &hint);
                }
            }
        }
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

    async fn tool_preview(
        &self,
        call: &nagent_blueprints::ToolCall,
        ctx: &RunCtx,
    ) -> Result<Option<Value>, RuntimeError> {
        let agent = self.resolve_tool_agent(call, ctx).await?;
        let uctx = self.user_ctx(ctx);
        let decision = agent.requires_confirmation(&uctx, &call.args);
        if decision.is_allowed() {
            return Ok(None);
        }
        // A persisted per-user grant (Settings → Tools "Toujours
        // autoriser") skips the park — but only when the agent allows
        // permanent overrides (writes like `email_send` stay pinned).
        if agent.allow_permanent_override()
            && self.has_permanent_grant(ctx.user_id, &call.agent).await?
        {
            return Ok(None);
        }
        let reason = match decision {
            nagent_agents::ConfirmationDecision::NeedsConfirmation { reason } => reason,
            nagent_agents::ConfirmationDecision::Allow => unreachable!("checked above"),
        };
        // Park the call now so the `node_awaiting_approval` SSE frame
        // can carry the approval row id and the UI can decide it
        // directly; `run_tool` then waits on the parked waiter.
        let row = self
            .store
            .for_user(ctx.user_id)
            .pending_approvals()
            .create(nagent_db::NewPendingApproval {
                run_id: ctx.run_id,
                tool_name: call.agent.clone(),
                args_summary: args_summary(&call.args),
            })
            .await
            .map_err(|e| RuntimeError::Failed(format!("park approval: {e}")))?;
        self.approvals.park_call(ctx.run_id, &call.agent, row.id);
        Ok(Some(json!({
            "reason": reason,
            "args": args_summary(&call.args),
            "approval_id": row.id.to_string(),
        })))
    }

    async fn run_tool(
        &self,
        call: nagent_blueprints::ToolCall,
        ctx: &RunCtx,
    ) -> Result<NodeOutput, RuntimeError> {
        let agent = self.resolve_tool_agent(&call, ctx).await?;
        let uctx = self.user_ctx(ctx);
        let mut approval_id: Option<Uuid> = None;
        if !agent.requires_confirmation(&uctx, &call.args).is_allowed()
            && !(agent.allow_permanent_override()
                && self.has_permanent_grant(ctx.user_id, &call.agent).await?)
        {
            // The parked row was created by `tool_preview` (which the
            // engine always calls first); fall back to parking here so
            // a direct `run_tool` without preview still fail-closes.
            let parked = match self.approvals.parked_id(ctx.run_id, &call.agent) {
                Some(id) => id,
                None => {
                    let row = self
                        .store
                        .for_user(ctx.user_id)
                        .pending_approvals()
                        .create(nagent_db::NewPendingApproval {
                            run_id: ctx.run_id,
                            tool_name: call.agent.clone(),
                            args_summary: args_summary(&call.args),
                        })
                        .await
                        .map_err(|e| RuntimeError::Failed(format!("park approval: {e}")))?;
                    self.approvals.park_call(ctx.run_id, &call.agent, row.id);
                    row.id
                }
            };
            approval_id = Some(parked);
            let rx = self
                .approvals
                .take_waiter(parked)
                .ok_or_else(|| RuntimeError::Failed("approval waiter missing".into()))?;
            let deadline = tokio::time::Instant::from_std(ctx.deadline);
            match tokio::time::timeout_at(deadline, rx).await {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    return Err(RuntimeError::Failed("tool call denied by the user".into()));
                }
                Ok(Err(_)) => {
                    return Err(RuntimeError::Failed(
                        "approval channel closed without a decision".into(),
                    ));
                }
                Err(_) => return Err(RuntimeError::Deadline),
            }
        }
        // Agent errors are already redacted by the agents themselves
        // (AGENTS.md §6); the text is agent output, capped downstream
        // by the engine like every other node output.
        let result = agent
            .invoke(&uctx, call.args)
            .await
            .map_err(|e| RuntimeError::Failed(e.to_string()))?;
        Ok(NodeOutput {
            text: result,
            meta: json!({
                "agent": call.agent,
                "approval_id": approval_id.map(|u| u.to_string()),
            }),
        })
    }
}

impl ServerRuntime {
    /// Resolve + allowlist-check the agent of a `tool.*` call. The
    /// graph validator already restricts node types to known
    /// descriptors, but the run re-checks the allowlist so a stale or
    /// hand-edited graph row cannot reach a non-allowlisted agent.
    async fn resolve_tool_agent(
        &self,
        call: &nagent_blueprints::ToolCall,
        _ctx: &RunCtx,
    ) -> Result<Arc<dyn nagent_agents::Agent>, RuntimeError> {
        if !tool_agent_allowed(&self.tool_agents, &call.agent) {
            return Err(RuntimeError::Failed(format!(
                "agent `{}` is not allowlisted as a blueprint tool node",
                call.agent
            )));
        }
        self.agents
            .get(&call.agent)
            .ok_or_else(|| RuntimeError::Failed(format!("unknown agent `{}`", call.agent)))
    }

    /// Per-run `UserContext` — same wiring the chat tool loop uses:
    /// the boot-time `CredentialResolver` wrapped in a
    /// `ResolverSecretSource`. When
    /// the run has an attached dev sandbox (plan 1796759253278), the
    /// context gets the sandbox root + effective capabilities + quota
    /// source so the `local_*` tools confine to it.
    fn user_ctx(&self, ctx: &RunCtx) -> nagent_agents::UserContext {
        let user_id = ctx.user_id;
        let mut uctx = match &self.resolver {
            Some(r) => nagent_agents::UserContext::new(
                user_id,
                self.services.clone(),
                Arc::new(crate::agents::ResolverSecretSource::new(r.clone())),
            ),
            None => nagent_agents::UserContext::for_tests(user_id, self.services.clone()),
        };
        if let Some(root) = &ctx.sandbox_root {
            let quota: Option<Arc<dyn nagent_agents::agents::SandboxQuotaSource>> = self
                .sandboxes
                .as_ref()
                .map(|s| Arc::new(crate::sandboxes::QuotaSource { state: s.clone() }) as _);
            uctx.set_sandbox(root.clone(), ctx.sandbox_write, ctx.sandbox_exec, quota);
        }
        uctx
    }

    async fn has_permanent_grant(&self, user_id: Uuid, tool: &str) -> Result<bool, RuntimeError> {
        let rows = self
            .store
            .for_user(user_id)
            .tool_permissions()
            .list()
            .await
            .map_err(|e| RuntimeError::Failed(format!("tool permissions read: {e}")))?;
        Ok(rows.iter().any(|r| r.tool_name == tool))
    }
}

/// Capped argument summary for the approval card / `pending_approvals`
/// row. Tool args come from the user-authored graph (upstream text
/// included) and never carry a credential — secrets are read from the
/// vault inside the agent (AGENTS.md §6) — but cap anyway so a huge
/// upstream blob cannot bloat the row.
fn args_summary(args: &Value) -> String {
    const CAP: usize = 512;
    let raw = args.to_string();
    if raw.len() <= CAP {
        raw
    } else {
        format!("{}…", &raw[..CAP])
    }
}

fn build_messages(req: &LlmRequest) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = &req.system
        && !system.trim().is_empty()
    {
        messages.push(json!({ "role": "system", "content": system }));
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
