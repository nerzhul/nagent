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
    LlmRequest, Node, NodeCategory, NodeDescriptor, NodeOutput, PortSpec, PortType, RunCtx,
    Runtime, RuntimeError,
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
    pub agents: nagent_agents::AgentRegistry,
    pub services: Arc<nagent_agents::ServiceRegistry>,
    pub resolver: Option<Arc<crate::credentials::CredentialResolver>>,
    /// Parked-approval wake-up channel shared with the approve/deny
    /// routes via `BlueprintsState.approvals`.
    pub approvals: Arc<super::approvals::RunApprovalRegistry>,
    /// Allowlist of agents exposed as `tool.<agent>` nodes
    /// (`[blueprints].tool_agents`); exact names or `prefix_*`.
    pub tool_agents: Vec<String>,
    /// Dev-sandbox subsystem state — used to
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

/// Map a JSON-Schema type name to a blueprint port type. Absent or
/// unknown types fall back to `Text` — the legacy default every
/// undeclared port carries.
fn schema_type_to_port_type(ty: &str) -> PortType {
    match ty {
        "integer" | "number" => PortType::Number,
        "boolean" => PortType::Bool,
        "object" | "array" => PortType::Json,
        _ => PortType::Text,
    }
}

/// Derive a `tool.*` descriptor's input ports from the agent's
/// `parameters_schema`: one typed port
/// per schema property, plus the legacy `input` template channel —
/// which stays untyped so edges into it keep the `{{input}}`
/// substitution behavior instead of overriding a same-named arg.
fn derive_input_ports(schema: &Value) -> (Vec<String>, Vec<(String, PortType)>) {
    let mut types: Vec<(String, PortType)> = Vec::new();
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (name, prop) in props {
            let ty = prop.get("type").and_then(Value::as_str).unwrap_or("");
            types.push((name.clone(), schema_type_to_port_type(ty)));
        }
    }
    let mut ports = vec!["input".to_string()];
    ports.extend(types.iter().map(|(name, _)| name.clone()));
    (ports, types)
}

/// Derive a `tool.*` descriptor's typed output ports from the agent's
/// `output_schema`: one port per
/// `properties` entry. The implicit `out` text channel is unchanged;
/// `None` / no `properties` = no typed ports.
fn derive_output_ports(schema: Option<&Value>) -> Vec<PortSpec> {
    let Some(props) = schema
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    props
        .iter()
        .map(|(name, prop)| PortSpec {
            name: name.clone(),
            ty: schema_type_to_port_type(prop.get("type").and_then(Value::as_str).unwrap_or("")),
        })
        .collect()
}

/// JSON-Schema type conformance of an extracted value. An absent or
/// unknown declared type accepts anything (the port is untyped on the
/// wire).
fn extracted_type_matches(value: &Value, declared: &str) -> bool {
    match declared {
        "integer" => value.as_i64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => true,
    }
}

/// Resolve the `x-extract` JSON pointers of an agent's `output_schema`
/// against its result envelope. Every
/// pointer that resolves AND matches the declared property type
/// becomes a typed port value the engine wires into downstream args;
/// a miss or a type mismatch drops the port and returns a warning
/// instead — the node's text output stays the fallback, so schema
/// drift never hard-fails a run.
fn extract_typed_ports(
    result: &str,
    schema: &Value,
) -> (serde_json::Map<String, Value>, Vec<Value>) {
    let mut ports = serde_json::Map::new();
    let mut warnings = Vec::new();
    let Some(extracts) = schema.get("x-extract").and_then(Value::as_object) else {
        return (ports, warnings);
    };
    let parsed: Value = match serde_json::from_str(result) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(json!({ "error": format!("result is not JSON: {e}") }));
            return (ports, warnings);
        }
    };
    let props = schema.get("properties").and_then(Value::as_object);
    for (port, pointer) in extracts {
        let Some(pointer) = pointer.as_str() else {
            warnings.push(json!({
                "port": port,
                "error": "x-extract entry is not a string pointer",
            }));
            continue;
        };
        let declared = props
            .and_then(|p| p.get(port))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match parsed.pointer(pointer) {
            None => warnings.push(json!({
                "port": port,
                "pointer": pointer,
                "error": "pointer did not resolve in the result envelope",
            })),
            Some(value) if !extracted_type_matches(value, declared) => warnings.push(json!({
                "port": port,
                "pointer": pointer,
                "error": format!("extracted value does not match the declared `{declared}` type"),
            })),
            Some(value) => {
                ports.insert(port.clone(), value.clone());
            }
        }
    }
    (ports, warnings)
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
/// `accounts` blob.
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
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: "Fetch a GitHub PR (detail/diff/files/commits/comments/reviews/ci) from your configured account".into(),
                schema: None,
            },
            NodeDescriptor {
                type_id: "input.shortcut_story".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: "Fetch a Shortcut story (detail/comments) or search stories".into(),
                schema: None,
            },
            NodeDescriptor {
                type_id: "input.webhook_event".into(),
                category: NodeCategory::Input,
                input_ports: vec![],
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: "The bounded webhook-event excerpt that triggered this run (empty on manual/schedule runs)".into(),
                schema: None,
            },
        ];
        // L2 daily-brief data sources: dedicated `input.*` providers
        // so
        // a scheduled brief is customizable (task params) and runs
        // unattended (no confirmation ladder), without touching the
        // `tool_agents` allowlist.
        for spec in super::inputs::specs() {
            descs.push(NodeDescriptor {
                type_id: format!("input.{}", spec.provider),
                category: NodeCategory::Input,
                input_ports: vec![],
                input_port_types: vec![],
                output_ports: vec![],
                has_output: true,
                hint: spec.hint.into(),
                schema: Some(spec.schema),
            });
        }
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
                // Typed ports: the
                // node's input ports are derived from the agent's
                // `parameters_schema` (one typed port per schema
                // property, plus the legacy `input` template
                // channel), its typed output ports from
                // `output_schema` — `None` keeps the single text
                // `out` channel.
                let parameters_schema = agent.parameters_schema();
                let (input_ports, input_port_types) = derive_input_ports(&parameters_schema);
                let output_ports = derive_output_ports(agent.output_schema().as_ref());
                descs.push(NodeDescriptor {
                    type_id: format!("tool.{name}"),
                    category: NodeCategory::Tool,
                    input_ports,
                    input_port_types,
                    output_ports,
                    has_output: true,
                    hint: format!("Run `{name}` mid-run — {short}"),
                    schema: Some(parameters_schema),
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
            // The bounded webhook-event excerpt the drain injected into
            // the node config. `{}` on a
            // manual/schedule run of the same blueprint — fail-soft. The
            // engine's render fences this `input.*` output as untrusted.
            "webhook_event" => {
                let text = node
                    .config
                    .get("webhook_event")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                Ok(NodeOutput {
                    text,
                    meta: json!({ "source": "webhook_event" }),
                })
            }
            // L2 daily-brief data sources.
            "email_inbox" => super::inputs::email_inbox(self, ctx, &node.config).await,
            "caldav_today" => super::inputs::caldav_today(self, ctx, &node.config).await,
            "github_notifications" => {
                super::inputs::github_notifications(self, ctx, &node.config).await
            }
            "reminders" => super::inputs::reminders(self, ctx, &node.config).await,
            "weather" => super::inputs::weather(self, ctx, &node.config).await,
            other => Err(RuntimeError::Failed(format!(
                "unknown input provider `input.{other}`"
            ))),
        }
    }

    async fn run_llm(&self, req: LlmRequest, ctx: &RunCtx) -> Result<NodeOutput, RuntimeError> {
        let Some(llm) = self.llm.as_ref() else {
            return Err(RuntimeError::Failed("the LLM proxy is disabled".into()));
        };
        // L2 principle:
        // blueprints run on the caller's own configured providers —
        // the instance provider is not a dependency. A full
        // `provider/model` id resolves as-is (per-user providers
        // included); a bare id resolves against the caller's enabled
        // per-user providers when the internal provider is off.
        let internal_off = self.internal_provider_disabled(ctx.user_id).await;
        let model = if req.model.contains('/') || !internal_off {
            req.model.clone()
        } else {
            match provider_full_id_for_bare_model(
                &self.store,
                &self.http,
                &self.key,
                Some(&llm.cfg),
                ctx.user_id,
                &req.model,
            )
            .await?
            {
                Some(full) => full,
                None => req.model.clone(),
            }
        };
        let headers = axum::http::HeaderMap::new();
        let resolved = crate::llm::resolve::resolve_upstream(
            Some(llm),
            self.auth.as_ref(),
            Some(ctx.user_id),
            &headers,
            Some(model.clone()),
        )
        .await
        .map_err(|e| {
            let mut msg = format!("provider resolution: {e}");
            if !model.contains('/') {
                if internal_off {
                    msg.push_str(
                        " — none of your enabled per-user providers offers this bare model \
                         id: pick a `provider/model` id from the Model combobox (your \
                         providers' models are listed there), or add a provider that serves it",
                    );
                } else {
                    msg.push_str(
                        " — the bare model id was not resolved on the `internal` provider: \
                         check the model name, or set a full `provider/model` id on the node",
                    );
                }
            }
            RuntimeError::Failed(msg)
        })?;
        let cfg = resolved.cfg.clone();
        let model = resolved.model.clone();

        let mut body = json!({
            "model": model,
            "messages": build_messages(&req),
            "stream": false,
        });
        // ephemeral sandbox hint on the run's LLM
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
            // compact detected project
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
        // Set before the adapter on purpose: the adapter consumes
        // `reasoning.level` (maps it onto the provider's knob, drops
        // `auto`/unknown levels fail-open) — same contract as the chat
        // client's request body.
        if let Some(level) = &req.reasoning_level {
            body["reasoning"] = json!({ "level": level });
        }
        crate::llm::provider::adapt_request_body(&mut body, &cfg);

        let resp = crate::llm::send::chat_request(&llm.client.http, &cfg, &body)
            .timeout(cfg.request_timeout)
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
            // request (and its key) is not (AGENTS.md §6). Prefer the
            // structured error `message` over the raw JSON body so a
            // strict upstream's 400 reads as one line in the run view.
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.pointer("/message")
                        .or_else(|| v.pointer("/error/message"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| truncate_str(&text, 500).to_string());
            return Err(RuntimeError::Failed(format!(
                "upstream llm error (HTTP {status}): {detail}"
            )));
        }
        let parsed: Value = serde_json::from_str(&text)
            .map_err(|e| RuntimeError::Failed(format!("upstream llm json: {e}")))?;
        let usage = parsed.pointer("/usage").cloned().unwrap_or(Value::Null);
        // Empty or unrecognized content must fail loudly: reasoning
        // models answering with structured content parts were silently
        // read as an empty answer, and the run view then dumped the raw
        // inputs as if they were the model's output.
        let content = match crate::llm::response::response_assistant_text(&parsed) {
            Some(text) if !text.trim().is_empty() => text,
            _ => {
                return Err(RuntimeError::Failed(format!(
                    "the model returned no usable answer — {}; check the node's max_tokens \
                     and reasoning level, or the provider's response format",
                    crate::llm::response::describe_response_shape(&parsed)
                )));
            }
        };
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
        // autoriser") or the run task's HL2 scoped grant skips the
        // park — but only when the agent allows permanent overrides
        // (writes like `email_send` stay pinned). The scoped skip is
        // audited in `run_tool`, the point where the call actually
        // proceeds.
        if agent.allow_permanent_override()
            && (self.has_permanent_grant(ctx.user_id, &call.agent).await?
                || self
                    .has_scoped_run_grant(ctx, &call.agent, &call.args)
                    .await?)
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
        let needs_confirmation = !agent.requires_confirmation(&uctx, &call.args).is_allowed();
        let mut granted = false;
        if needs_confirmation && agent.allow_permanent_override() {
            if self.has_permanent_grant(ctx.user_id, &call.agent).await? {
                // Permanent per-user grant: the grant row is the record.
                granted = true;
            } else if self
                .has_scoped_run_grant(ctx, &call.agent, &call.args)
                .await?
            {
                // Scoped grant: a grant for the run's own
                // task auto-approves this tool for this task's runs
                // (no product surface creates them in v1 — the
                // machinery is the foundation the schedule autonomy
                // levels and the factory board wire into). The grant
                // row is the authorization record; this row the
                // execution record, visible on the run's approvals
                // (`decided_by = scoped_grant`).
                self.record_auto_approval(ctx, &call).await?;
                granted = true;
            }
        }
        if needs_confirmation && !granted {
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
                    // AR3: the human denied the parked call — record
                    // it against the agent (no dispatch happened, so
                    // no duration is accumulated).
                    crate::observability::AGENT_METRICS.note_invocation(&call.agent, "denied", 0);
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
        let invoke_started = std::time::Instant::now();
        let result = agent.invoke(&uctx, call.args).await;
        // AR3: per-agent Prometheus counter — ok / error + dispatch
        // latency, same registry the chat tool loop feeds.
        let dispatch_ms = invoke_started.elapsed().as_millis() as u64;
        crate::observability::AGENT_METRICS.note_invocation(
            &call.agent,
            if result.is_ok() { "ok" } else { "error" },
            dispatch_ms,
        );
        let result = result.map_err(|e| RuntimeError::Failed(e.to_string()))?;
        let mut meta = json!({
            "agent": call.agent,
            "approval_id": approval_id.map(|u| u.to_string()),
        });
        // Typed output ports: resolve the
        // agent's `x-extract` JSON pointers against its result
        // envelope; every hit becomes a typed port value the engine
        // wires into downstream args. A miss drops the port and
        // records a warning under `meta.port_warnings` — the node
        // keeps its text output and consumers fall back to it.
        if let Some(schema) = agent.output_schema() {
            let (ports, warnings) = extract_typed_ports(&result, &schema);
            if !ports.is_empty() {
                meta["ports"] = Value::Object(ports);
            }
            if !warnings.is_empty() {
                meta["port_warnings"] = Value::Array(warnings);
            }
        }
        Ok(NodeOutput { text: result, meta })
    }
}

impl ServerRuntime {
    /// Resolve + allowlist-check the agent of a `tool.*` call. The
    /// graph validator already restricts node types to known
    /// descriptors, but the run re-checks the allowlist so a stale or
    /// hand-edited graph row cannot reach a non-allowlisted agent.
    ///
    /// Plan P1-7: the call arguments are schema-validated here —
    /// `resolve_tool_agent` is the single choke point for both
    /// `tool_preview` and `run_tool`, so an invalid call fails before
    /// an approval row is created and is validated again before
    /// execution.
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
        let agent = self
            .agents
            .get(&call.agent)
            .ok_or_else(|| RuntimeError::Failed(format!("unknown agent `{}`", call.agent)))?;
        if let Err(e) = nagent_agents::validate_agent_args(agent.as_ref(), &call.args) {
            return Err(RuntimeError::Failed(e.to_string()));
        }
        Ok(agent)
    }

    /// Per-run `UserContext` — same wiring the chat tool loop uses:
    /// the boot-time `CredentialResolver` wrapped in a
    /// `ResolverSecretSource`. When
    /// the run has an attached dev sandbox, the
    /// context gets the sandbox root + effective capabilities + quota
    /// source so the `local_*` tools confine to it.
    ///
    /// `pub(super)` so the `input.*` providers in [`super::inputs`]
    /// (L2 daily brief) can build the same
    /// context when they delegate to an agent directly.
    pub(super) fn user_ctx(&self, ctx: &RunCtx) -> nagent_agents::UserContext {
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

    /// Whether the `internal` (instance) provider is off for this
    /// user — boot config (`[llm].enabled`) or the per-user runtime
    /// override. Mirrors `resolve_upstream`'s internal branch so the
    /// bare-id provider scan runs exactly when the instance path
    /// cannot serve.
    async fn internal_provider_disabled(&self, user_id: Uuid) -> bool {
        let cfg_off = match self.llm.as_ref() {
            Some(s) => !s.cfg.enabled,
            None => true,
        };
        if cfg_off {
            return true;
        }
        let Some(auth) = self.auth.as_ref() else {
            return false;
        };
        match auth
            .store
            .for_user(user_id)
            .llm_internal_override()
            .get()
            .await
        {
            Ok(Some(ov)) => !ov.enabled,
            _ => false,
        }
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

    /// Whether the run's task carries an HL2 scoped grant covering
    /// this call (P0-1): a grant for the run's own task whose
    /// `arg_pattern` matches the args. Withheld while the task gates
    /// on green CI — the head branch is not human-pushed yet at
    /// approval time, so CI cannot be verified and the call fails
    /// closed to the human. `None` task (manual or non-task run): no
    /// scoped grant fires; the chat tool loop never sees them either
    /// (no task context there).
    async fn has_scoped_run_grant(
        &self,
        ctx: &RunCtx,
        tool: &str,
        args: &Value,
    ) -> Result<bool, RuntimeError> {
        let Some(task_id) = ctx.task_id else {
            return Ok(false);
        };
        if ctx.task_require_green_ci {
            return Ok(false);
        }
        self.store
            .for_user(ctx.user_id)
            .tool_permissions()
            .has_scoped(task_id, tool, args)
            .await
            .map_err(|e| RuntimeError::Failed(format!("scoped grant read: {e}")))
    }

    /// Record an autonomous approval (the audit trail of an HL2
    /// scoped-grant skip): a `pending_approvals` row born `approved`
    /// with `decided_by = scoped_grant`, visible on the run's
    /// approvals surface. `args_summary` stays capped
    /// (AGENTS.md §6).
    async fn record_auto_approval(
        &self,
        ctx: &RunCtx,
        call: &nagent_blueprints::ToolCall,
    ) -> Result<(), RuntimeError> {
        self.store
            .for_user(ctx.user_id)
            .pending_approvals()
            .record_auto(ctx.run_id, &call.agent, &args_summary(&call.args))
            .await
            .map_err(|e| RuntimeError::Failed(format!("auto-approval audit: {e}")))?;
        Ok(())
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

/// Resolve a bare model id against the caller's enabled per-user LLM
/// providers (L2 principle: blueprints use the
/// user's own configured providers; the instance provider is not a
/// dependency). Each enabled provider's model list is fetched
/// best-effort — degrading to its `default_model` on failure, the same
/// contract the `/api/features` model groups use — then filtered by
/// the provider's `visible_models`. Exactly one provider offering the
/// model yields its full `provider/model` id; several yield an
/// ambiguity error; none yields `Ok(None)` so the caller falls through
/// to the usual resolution (which surfaces the raw resolve error).
pub(super) async fn provider_full_id_for_bare_model(
    store: &nagent_db::Db,
    http: &reqwest::Client,
    key: &CredentialsKey,
    instance_cfg: Option<&crate::config::LlmConfig>,
    user_id: Uuid,
    bare: &str,
) -> Result<Option<String>, RuntimeError> {
    let rows = store
        .for_user(user_id)
        .llm_providers()
        .list()
        .await
        .map_err(|e| RuntimeError::Failed(format!("llm providers read: {e}")))?;
    let mut hits: Vec<String> = Vec::new();
    for row in rows.into_iter().filter(|r| r.enabled) {
        let api_key = store
            .for_user(user_id)
            .credentials()
            .fetch(&crate::llm::providers::vault_service(&row.name), "api_key")
            .await
            .ok()
            .flatten()
            .and_then(|cred| decrypt_row(key, &cred).ok())
            .map(|s| s.expose_secret().to_string());
        let auth_headers: Vec<(axum::http::HeaderName, axum::http::HeaderValue)> =
            if row.kind == "anthropic" {
                let mut tmp = instance_cfg.cloned().unwrap_or_default();
                tmp.api_key = api_key.clone();
                crate::llm::anthropic::auth_headers(&tmp)
            } else {
                crate::llm::client::bearer_header(api_key.as_deref())
                    .into_iter()
                    .collect()
            };
        let models = crate::llm::proxy::fetch_models_for(
            http,
            &row.base_url,
            &auth_headers,
            &row.default_model,
        )
        .await;
        let models = crate::llm::resolve::filter_visible(models, &row.visible_models);
        if models.iter().any(|m| m == bare) {
            hits.push(row.name);
        }
    }
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some(format!("{}/{}", hits[0], bare))),
        _ => Err(RuntimeError::Failed(format!(
            "the model `{bare}` is offered by several of your enabled providers ({}); \
             set the full `provider/model` id on the node",
            hits.join(", ")
        ))),
    }
}

#[cfg(test)]
mod provider_scan_tests {
    use super::*;

    /// A base_url nothing listens on: `fetch_models_for` degrades to
    /// the provider's `default_model` (connection refused is fast).
    const DEAD_URL: &str = "http://127.0.0.1:1";

    async fn setup(tag: &str) -> (nagent_db::Db, Uuid) {
        let cfg = nagent_server::config::AuthConfig {
            enabled: true,
            backends: vec![nagent_server::config::AuthBackendKind::Local],
            public_url: "https://example.com".into(),
            session_ttl_days: 7,
            csrf_header: "x-csrf-token".into(),
            db: nagent_server::config::AuthDbConfig {
                backend: "sqlite".into(),
                url: format!(
                    "sqlite://file:{tag}_{}?mode=memory&cache=shared",
                    Uuid::new_v4()
                ),
                max_connections: 1,
                auto_migrate: true,
            },
            ..Default::default()
        };
        let opts: nagent_db::DbOptions = (&cfg).into();
        let store = nagent_db::Db::connect(&opts).await.expect("store");
        store.migrate().await.expect("migrate");
        let user = store
            .admin()
            .users
            .create(&format!("{tag}@example.com"), "Scan", "local", Some(b"h"))
            .await
            .expect("user");
        (store, user)
    }

    async fn add_provider(
        store: &nagent_db::Db,
        user: Uuid,
        name: &str,
        default_model: &str,
        enabled: bool,
    ) {
        store
            .for_user(user)
            .llm_providers()
            .create(nagent_db::NewLlmProvider {
                name: name.into(),
                kind: "openai".into(),
                base_url: DEAD_URL.into(),
                default_model: default_model.into(),
                visible_models: "\"all\"".into(),
                enabled,
            })
            .await
            .expect("provider");
    }

    fn key() -> CredentialsKey {
        CredentialsKey::from_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
            .expect("key")
    }

    #[tokio::test]
    async fn single_provider_offering_the_model_yields_its_full_id() {
        let (store, user) = setup("scan_one").await;
        add_provider(&store, user, "p1", "m-1", true).await;
        let got = provider_full_id_for_bare_model(
            &store,
            &reqwest::Client::new(),
            &key(),
            None,
            user,
            "m-1",
        )
        .await
        .expect("ok");
        assert_eq!(got.as_deref(), Some("p1/m-1"));
    }

    #[tokio::test]
    async fn no_provider_offering_the_model_yields_none() {
        let (store, user) = setup("scan_none").await;
        add_provider(&store, user, "p1", "m-9", true).await;
        let got = provider_full_id_for_bare_model(
            &store,
            &reqwest::Client::new(),
            &key(),
            None,
            user,
            "m-1",
        )
        .await
        .expect("ok");
        assert_eq!(got, None);
    }

    #[tokio::test]
    async fn several_providers_offering_the_model_is_an_ambiguity_error() {
        let (store, user) = setup("scan_two").await;
        add_provider(&store, user, "p1", "m-2", true).await;
        add_provider(&store, user, "p2", "m-2", true).await;
        let err = provider_full_id_for_bare_model(
            &store,
            &reqwest::Client::new(),
            &key(),
            None,
            user,
            "m-2",
        )
        .await
        .expect_err("ambiguous");
        let msg = format!("{err:?}");
        assert!(msg.contains("p1") && msg.contains("p2"), "{msg}");
    }

    #[tokio::test]
    async fn disabled_providers_are_ignored() {
        let (store, user) = setup("scan_disabled").await;
        add_provider(&store, user, "p1", "m-1", false).await;
        let got = provider_full_id_for_bare_model(
            &store,
            &reqwest::Client::new(),
            &key(),
            None,
            user,
            "m-1",
        )
        .await
        .expect("ok");
        assert_eq!(got, None);
    }
}

#[cfg(test)]
mod typed_ports_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn extract_typed_ports_resolves_the_pointer_subset() {
        // The `x-extract` pointers resolve against the envelope with
        // serde_json's RFC 6901 walker: nested objects, array
        // indices and `~0`/`~1` escapes; any miss drops the port.
        let schema = json!({
            "properties": {
                "number": { "type": "integer" },
                "second": { "type": "integer" },
                "escaped": { "type": "integer" },
                "missing": { "type": "integer" }
            },
            "x-extract": {
                "number": "/data/pull_requests/0/number",
                "second": "/data/pull_requests/1/number",
                "escaped": "/data/a~1b/c~0d",
                "missing": "/data/nope"
            }
        });
        let result = json!({
            "ok": true,
            "data": {
                "pull_requests": [
                    { "number": 42 },
                    { "number": 7 }
                ],
                "a/b": { "c~d": 5 }
            }
        })
        .to_string();
        let (ports, warnings) = extract_typed_ports(&result, &schema);
        assert_eq!(ports.get("number"), Some(&json!(42)));
        assert_eq!(ports.get("second"), Some(&json!(7)));
        assert_eq!(ports.get("escaped"), Some(&json!(5)));
        assert!(!ports.contains_key("missing"));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn extract_typed_ports_hits_and_warns_on_drift() {
        let schema = json!({
            "properties": {
                "number": { "type": "integer" },
                "title": { "type": "string" },
                "flag": { "type": "boolean" }
            },
            "x-extract": {
                "number": "/data/pull_requests/0/number",
                "title": "/data/pull_requests/0/gone",
                "flag": "/data/pull_requests/0/number"
            }
        });
        let result = r#"{"ok":true,"data":{"pull_requests":[{"number":42,"title":"fix"}]}}"#;
        let (ports, warnings) = extract_typed_ports(result, &schema);
        // The hit flows with its real JSON type.
        assert_eq!(ports.get("number"), Some(&json!(42)));
        // A pointer miss drops the port and warns.
        assert!(!ports.contains_key("title"));
        // A declared-type mismatch drops the port and warns (an
        // integer is not a boolean).
        assert!(!ports.contains_key("flag"));
        assert_eq!(warnings.len(), 2);
        let msgs: Vec<String> = warnings
            .iter()
            .map(|w| w["error"].as_str().unwrap().to_string())
            .collect();
        assert!(
            msgs.iter().any(|m| m.contains("did not resolve")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("does not match")),
            "{msgs:?}"
        );
    }

    #[test]
    fn extract_typed_ports_without_x_extract_or_with_bad_result() {
        // No `x-extract` = no ports, no warnings (agents without
        // typed outputs).
        let (ports, warnings) = extract_typed_ports(
            r#"{"ok":true}"#,
            &json!({ "properties": { "number": { "type": "integer" } } }),
        );
        assert!(ports.is_empty());
        assert!(warnings.is_empty());
        // A non-JSON result drops every port with one warning — the
        // node keeps its text output (schema drift never hard-fails).
        let schema = json!({
            "properties": { "number": { "type": "integer" } },
            "x-extract": { "number": "/data/number" }
        });
        let (ports, warnings) = extract_typed_ports("not json at all", &schema);
        assert!(ports.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0]["error"].as_str().unwrap().contains("not JSON"));
    }

    #[test]
    fn extract_typed_ports_accepts_unknown_declared_types() {
        // A property without a declared type accepts any extracted
        // value (the port is untyped on the wire).
        let schema = json!({
            "properties": { "blob": {} },
            "x-extract": { "blob": "/data/blob" }
        });
        let result = r#"{"ok":true,"data":{"blob":{"anything":[1,2]}}}"#;
        let (ports, warnings) = extract_typed_ports(result, &schema);
        assert_eq!(ports.get("blob"), Some(&json!({ "anything": [1, 2] })));
        assert!(warnings.is_empty());
    }

    #[test]
    fn schema_type_to_port_type_mapping() {
        assert_eq!(schema_type_to_port_type("string"), PortType::Text);
        assert_eq!(schema_type_to_port_type("integer"), PortType::Number);
        assert_eq!(schema_type_to_port_type("number"), PortType::Number);
        assert_eq!(schema_type_to_port_type("boolean"), PortType::Bool);
        assert_eq!(schema_type_to_port_type("object"), PortType::Json);
        assert_eq!(schema_type_to_port_type("array"), PortType::Json);
        // Absent / unknown types keep the legacy Text default.
        assert_eq!(schema_type_to_port_type(""), PortType::Text);
        assert_eq!(schema_type_to_port_type("weird"), PortType::Text);
    }

    #[test]
    fn derive_input_ports_lists_legacy_channel_plus_typed_args() {
        let schema = json!({
            "type": "object",
            "properties": {
                "repo": { "type": "string" },
                "limit": { "type": "integer" },
                "dry_run": { "type": "boolean" },
                "filter": { "type": "object" },
                "bare": {}
            }
        });
        let (ports, types) = derive_input_ports(&schema);
        // The legacy `input` template channel stays first and
        // untyped; every schema property becomes a typed port.
        assert_eq!(ports[0], "input");
        assert!(!types.iter().any(|(name, _)| name == "input"));
        let by_name: BTreeMap<&str, PortType> =
            types.iter().map(|(n, t)| (n.as_str(), *t)).collect();
        assert_eq!(by_name["repo"], PortType::Text);
        assert_eq!(by_name["limit"], PortType::Number);
        assert_eq!(by_name["dry_run"], PortType::Bool);
        assert_eq!(by_name["filter"], PortType::Json);
        assert_eq!(by_name["bare"], PortType::Text);
        assert_eq!(ports.len(), 6);
    }

    #[test]
    fn derive_output_ports_from_output_schema() {
        // No output_schema = no typed ports (the implicit `out` text
        // channel is the only output).
        assert!(derive_output_ports(None).is_empty());
        assert!(derive_output_ports(Some(&json!({}))).is_empty());
        let schema = json!({
            "properties": {
                "number": { "type": "integer" },
                "title": { "type": "string" }
            },
            "x-extract": { "number": "/data/pull_requests/0/number" }
        });
        let ports = derive_output_ports(Some(&schema));
        let by_name: BTreeMap<&str, PortType> =
            ports.iter().map(|p| (p.name.as_str(), p.ty)).collect();
        assert_eq!(by_name["number"], PortType::Number);
        assert_eq!(by_name["title"], PortType::Text);
        assert_eq!(ports.len(), 2);
    }
}
