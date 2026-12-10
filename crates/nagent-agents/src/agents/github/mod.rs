//! GitHub agent family (plan 1795597719368, extended by plan
//! 1795894436141 and plan 1796022909851 gap G2) — twenty-two
//! **read-only** chat tools over the GitHub REST API with the
//! calling user's personal access token(s):
//!
//! | Tool | Endpoint |
//! | --- | --- |
//! | `github_me` | `GET /user` |
//! | `github_list_repos` | `GET /user/repos` or `GET /users/{owner}/repos` |
//! | `github_get_repo` | `GET /repos/{owner}/{repo}` |
//! | `github_list_issues` | `GET /repos/{owner}/{repo}/issues` |
//! | `github_get_issue` | `GET /repos/{owner}/{repo}/issues/{n}` |
//! | `github_list_prs` | `GET /repos/{owner}/{repo}/pulls` |
//! | `github_get_pr` | `GET /repos/{owner}/{repo}/pulls/{n}` |
//! | `github_list_notifications` | `GET /notifications` |
//! | `github_search_issues` | `GET /search/issues` |
//! | `github_read_file` | `GET /repos/{owner}/{repo}/contents/{path}` |
//! | `github_list_accounts` | — (vault metadata, no network) |
//! | `github_get_pr_files` | `GET /repos/{owner}/{repo}/pulls/{n}/files` (paginated) |
//! | `github_get_pr_diff` | `GET /repos/{owner}/{repo}/pulls/{n}` + diff `Accept` |
//! | `github_list_pr_commits` | `GET /repos/{owner}/{repo}/pulls/{n}/commits` |
//! | `github_list_pr_reviews` | `GET /repos/{owner}/{repo}/pulls/{n}/reviews` |
//! | `github_list_pr_comments` | `/pulls/{n}/comments` + `/issues/{n}/comments` (merged) |
//! | `github_get_repo_tree` | `GET /git/trees/{ref}?recursive=1` |
//! | `github_search_code` | `GET /search/code` (requires `repo:` in the query) |
//! | `github_list_org_repos` | `GET /orgs/{org}/repos` |
//! | `github_get_commit` | `GET /repos/{owner}/{repo}/commits/{sha}` |
//! | `github_list_workflow_runs` | `GET /repos/{owner}/{repo}/actions/runs` (or `/actions/workflows/{id}/runs`) |
//! | `github_get_job_log` | `GET /repos/{owner}/{repo}/actions/jobs/{job_id}/logs` (302 → signed URL, followed; `actions:read`) |
//!
//! ## Multi-account (plan 1795793328177)
//!
//! Every tool gains an optional **`account`** argument: a name from
//! `github.accounts`, `"default"` (the `personal_access_token`), or
//! `"all"` on the four account-scoped tools (`github_me`,
//! `github_list_repos`, `github_list_notifications`,
//! `github_search_issues`) to fan out across every configured
//! account and merge the results (items tagged `"account"`, deduped
//! by upstream `id`, per-account failures collected in
//! `account_errors`). Repo-scoped tools resolve repo → account via
//! the `github.repo_accounts` map, then live probing (first non-404
//! account wins, cached). `github_list_accounts` lists the
//! token-free account metadata so the LLM can discover accounts.
//!
//! All tools share one [`client::GithubClient`] shape (per-tool
//! instance built by the descriptor table, all draining the
//! shared `EgressPool::public()` client) and one short-lived
//! in-process cache keyed by `(user_id, account, tool, args)` —
//! the account is part of the key so two tokens never share an
//! entry. GitHub PAT quota is 5 000 req/h per token, so the
//! `cache_ttl_secs` default of 60 s keeps repeated questions cheap.
//!
//! Write tools (`github_create_issue`, `github_create_pr`,
//! `github_comment`) are deliberately out of scope for v1; the
//! descriptor table does not register them, so the LLM tool loop
//! returns "unknown tool" if a model tries.
//!
//! ## Confirmation posture
//!
//! Every tool is read-only but still hits a third-party service
//! with the user's credentials, so every call requires the
//! inline approval card (strict per-call, plan 1791834996882 —
//! no same-turn re-call shortcut). The session-wide "Toujours
//! pour cette session" override is allowed for all of them
//! (the trait default). The confirmation card names the resolved
//! account(s) — never the token.

pub mod accounts;
pub mod client;
pub mod create_comment;
pub mod create_issue;
pub mod create_pr;
pub mod get_commit;
pub mod get_issue;
pub mod get_job_log;
pub mod get_pr;
pub mod get_pr_diff;
pub mod get_pr_files;
pub mod get_repo;
pub mod get_repo_tree;
pub mod list_accounts;
pub mod list_issues;
pub mod list_notifications;
pub mod list_org_repos;
pub mod list_pr_comments;
pub mod list_pr_commits;
pub mod list_pr_reviews;
pub mod list_prs;
pub mod list_repos;
pub mod list_workflow_runs;
pub mod me;
pub mod read_file;
pub mod search_code;
pub mod search_issues;

pub use accounts::Account;
pub use client::GithubClient;

use std::future::Future;
use std::sync::Arc;

use serde_json::Value;

use crate::GithubAgentConfig;
use crate::agents::{AgentError, ConfirmationDecision, UserContext};

/// Run one tool end-to-end for one resolved account through the
/// two-tier cache (plan 1795894436141 residual §1):
/// L1 hit / live L2 row → served without network; L2 row with an
/// etag → `If-None-Match` revalidation (a `304` refreshes the entry
/// for free); otherwise an authenticated GET → projection → JSON
/// encode → cache store (L1 + L2). `project` receives the raw
/// upstream JSON and the agent config and returns the LLM-facing
/// envelope. The cache key is `(user_id, account_name, tool, args)`.
pub(crate) async fn run<F>(
    client: &GithubClient,
    ctx: &UserContext,
    account: &Account,
    tool: &str,
    args: &Value,
    endpoint: (&str, Vec<(String, String)>),
    project: F,
) -> Result<String, AgentError>
where
    F: FnOnce(&Value, &GithubAgentConfig) -> Value,
{
    let (path, query) = endpoint;
    use nagent_github::GetCached;
    match client
        .get_cached(&nagent_github::CachedGetRequest {
            token: &account.token,
            user_id: ctx.user_id(),
            account: &account.name,
            tool,
            args,
            path,
            query: &query,
            accept: nagent_github::ACCEPT_JSON,
        })
        .await
        .map_err(AgentError::from)?
    {
        GetCached::Cached { payload } | GetCached::NotModified { payload } => {
            tracing::debug!(agent = tool, account = %account.name, user_id = %ctx.user_id(), "github cache hit");
            Ok(payload)
        }
        GetCached::Fetched { body, etag } => {
            let raw: Value = serde_json::from_str(&body)
                .map_err(|e| AgentError::AgentFailed(format!("github parse: {e}")))?;
            let out = project(&raw, &client.cfg);
            let encoded = serde_json::to_string(&out)
                .map_err(|e| AgentError::AgentFailed(format!("github encode: {e}")))?;
            client
                .cache_put_tiered(
                    ctx.user_id(),
                    &account.name,
                    tool,
                    args,
                    encoded.clone(),
                    etag,
                )
                .await;
            Ok(encoded)
        }
    }
}

/// Text variant of [`run`]: same two-tier cache + revalidation
/// funnel, but the upstream reply is raw text (not JSON) and the
/// request carries a custom `Accept` header. `endpoint` is
/// `(path, query, accept)` — e.g. `ACCEPT_DIFF` for the PR diff
/// endpoint. `project` receives the body as `&str`.
pub(crate) async fn run_text<F>(
    client: &GithubClient,
    ctx: &UserContext,
    account: &Account,
    tool: &str,
    args: &Value,
    endpoint: (&str, Vec<(String, String)>, &str),
    project: F,
) -> Result<String, AgentError>
where
    F: FnOnce(&str, &GithubAgentConfig) -> Value,
{
    let (path, query, accept) = endpoint;
    use nagent_github::GetCached;
    match client
        .get_cached(&nagent_github::CachedGetRequest {
            token: &account.token,
            user_id: ctx.user_id(),
            account: &account.name,
            tool,
            args,
            path,
            query: &query,
            accept,
        })
        .await
        .map_err(AgentError::from)?
    {
        GetCached::Cached { payload } | GetCached::NotModified { payload } => {
            tracing::debug!(agent = tool, account = %account.name, user_id = %ctx.user_id(), "github cache hit");
            Ok(payload)
        }
        GetCached::Fetched { body, etag } => {
            let out = project(&body, &client.cfg);
            let encoded = serde_json::to_string(&out)
                .map_err(|e| AgentError::AgentFailed(format!("github encode: {e}")))?;
            client
                .cache_put_tiered(
                    ctx.user_id(),
                    &account.name,
                    tool,
                    args,
                    encoded.clone(),
                    etag,
                )
                .await;
            Ok(encoded)
        }
    }
}

/// Paginated variant of [`run`]: walks up to
/// `[agents.github].max_files_pages` pages of a list endpoint
/// (`page=N` appended to `query`, which must already carry
/// `per_page`), concatenates the array items, and hands the
/// projection a wrapper object
/// `{"items": [...], "pages_fetched": n, "complete": bool}` —
/// `complete` is false when the walk stopped on the page cap with
/// a full last page (more items may exist upstream). The whole
/// merged result is cached under the single `(user, account,
/// tool, args)` key.
pub(crate) async fn run_pages<F>(
    client: &GithubClient,
    ctx: &UserContext,
    account: &Account,
    tool: &str,
    args: &Value,
    endpoint: (&str, Vec<(String, String)>),
    project: F,
) -> Result<String, AgentError>
where
    F: FnOnce(&Value, &GithubAgentConfig) -> Value,
{
    let (path, query) = endpoint;
    if let Some(cached) = client
        .cache_get_tiered(ctx.user_id(), &account.name, tool, args)
        .await
    {
        tracing::debug!(agent = tool, account = %account.name, user_id = %ctx.user_id(), "github cache hit");
        return Ok(cached);
    }
    // Rate-limit short-circuit before burning page requests (the
    // paginated walk spends one quota unit per page).
    if let Some(e) = client.rate_limit_short_circuit(ctx.user_id(), &account.name) {
        return Err(AgentError::from(e));
    }
    let per_page = query
        .iter()
        .find(|(k, _)| k == "per_page")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let max_pages = client.cfg.max_files_pages.max(1);
    let mut items: Vec<Value> = Vec::new();
    let mut pages_fetched = 0usize;
    let mut complete = true;
    for page in 1..=max_pages {
        let mut q = query.clone();
        q.push(("page".to_string(), page.to_string()));
        let raw = client
            .get_with_account_tracked(ctx.user_id(), account, path, &q)
            .await?;
        let Some(arr) = raw.as_array() else {
            return Err(AgentError::AgentFailed(format!(
                "github {tool}: expected a JSON array from `{path}`, got {}",
                if raw.is_null() { "null" } else { "an object" }
            )));
        };
        let len = arr.len();
        items.extend(arr.iter().cloned());
        pages_fetched = page;
        if per_page == 0 || len < per_page {
            // A short (or empty) page ends the walk early.
            break;
        }
        if page == max_pages {
            // Stopped on the cap with a full page: more items may
            // exist upstream.
            complete = false;
        }
    }
    let wrapped = serde_json::json!({
        "items": items,
        "pages_fetched": pages_fetched,
        "complete": complete,
    });
    let out = project(&wrapped, &client.cfg);
    let encoded = serde_json::to_string(&out)
        .map_err(|e| AgentError::AgentFailed(format!("github encode: {e}")))?;
    // Paginated merges have no single upstream etag — persist with
    // `etag: None` (the entry is served from L2 while live, and
    // re-fetched plainly once expired).
    client
        .cache_put_tiered(
            ctx.user_id(),
            &account.name,
            tool,
            args,
            encoded.clone(),
            None,
        )
        .await;
    Ok(encoded)
}

/// Parse the optional `account` argument: `None`, a name, or
/// `"all"`. Whitespace-trimmed; empty string counts as absent.
pub(crate) fn parse_account_arg(args: &Value) -> Option<String> {
    args.get("account")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The shared `account` schema property added to every tool
/// (plan §2). `aggregates` enables the `"all"` fan-out value in the
/// description (only the four account-scoped tools aggregate).
pub(crate) fn account_prop(aggregates: bool) -> Value {
    let mut desc = "Which configured GitHub account to use: a name from `github_list_accounts`, or `\"default\"` (the personal access token). Omit for the default account.".to_string();
    if aggregates {
        desc.push_str(" `\"all\"` fans out across every configured account and merges the results (items tagged with their account).");
    }
    serde_json::json!({
        "type": "string",
        "description": desc,
    })
}

/// Resolve the account for a **repo-scoped** tool (plan §2.3):
///
/// 1. explicit `account` arg (not `"all"` — repo-scoped tools do
///    not fan out) → resolve by name;
/// 2. the persisted `github.repo_accounts` vault map, else the
///    in-memory map, else live probing of every account (first
///    non-404 wins; positives and negatives cached in memory for
///    `cache_ttl_secs`).
///
/// All-404 surfaces as an `Upstream 404` whose body lists the
/// account **names** tried — never tokens.
pub(crate) async fn resolve_repo_account(
    client: &GithubClient,
    ctx: &UserContext,
    repo: &str,
    account_arg: Option<&str>,
) -> Result<Account, AgentError> {
    if let Some(name) = account_arg.filter(|s| *s != nagent_github::ALL_ACCOUNTS) {
        return client.resolve_account(ctx, Some(name)).await;
    }
    let persisted: Option<std::collections::HashMap<String, String>> = match ctx
        .secret("github", "repo_accounts")
        .await
    {
        Ok(Some(blob)) => {
            use secrecy::ExposeSecret;
            serde_json::from_str::<std::collections::HashMap<String, String>>(blob.expose_secret())
                .ok()
        }
        _ => None,
    };
    let accounts = client.all_accounts(ctx).await?;
    let refs: Vec<nagent_github::AccountToken<'_>> = accounts
        .iter()
        .map(|a| nagent_github::AccountToken {
            name: &a.name,
            token: &a.token,
        })
        .collect();
    let (name, token) =
        nagent_github::resolve_repo_account(client, &refs, ctx.user_id(), repo, persisted.as_ref())
            .await
            .map_err(AgentError::from)?;
    Ok(Account { name, token })
}

/// `account: "all"` fan-out for the four account-scoped tools (plan
/// §2.2): run `call` concurrently (bounded by
/// `aggregate_concurrency`) across every configured account, merge
/// the per-account item lists with [`nagent_github::merge_tagged`]
/// (tagged `"account"`, deduped by upstream `id`, sorted by
/// `sort_key` desc), truncate to `limit`, and collect per-account
/// failures into an `account_errors` object. The call fails only
/// when **every** account fails. The merged envelope is cached
/// under the synthetic account name `"all"`.
///
/// `call` receives the resolved account and returns that account's
/// item list (already projected per-item by the caller's closure)
/// plus a per-account metadata value (e.g. search `total_count`).
/// Per-account item lists are cached under
/// `(user, account, "<tool>#items", args)`.
pub(crate) async fn run_all<Call, Fut>(
    client: &GithubClient,
    ctx: &UserContext,
    tool: &str,
    args: &Value,
    limit: usize,
    sort_key: &str,
    call: Call,
) -> Result<
    (
        Vec<Value>,
        serde_json::Map<String, Value>,
        serde_json::Map<String, Value>,
    ),
    AgentError,
>
where
    Call: Fn(Account) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(Vec<Value>, Value), AgentError>> + Send + 'static,
{
    let accounts = client.all_accounts(ctx).await?;
    let sem = Arc::new(tokio::sync::Semaphore::new(
        client.cfg.aggregate_concurrency.max(1),
    ));
    let client = client.clone();
    let call = Arc::new(call);
    let user_id = ctx.user_id();
    let mut set = tokio::task::JoinSet::new();
    for acc in accounts {
        let sem = sem.clone();
        let client = client.clone();
        let call = call.clone();
        let items_tool = format!("{tool}#items");
        let args = args.clone();
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            // Per-account item cache (distinct namespace from the
            // single-account envelope cache), two-tier: L1 + L2.
            if let Some(cached) = client
                .cache_get_tiered(user_id, &acc.name, &items_tool, &args)
                .await
            {
                return match serde_json::from_str::<Vec<Value>>(&cached) {
                    Ok(items) => Ok((acc.name.clone(), items, Value::Null)),
                    Err(e) => Err((
                        acc.name.clone(),
                        AgentError::AgentFailed(format!("github cache decode: {e}")),
                    )),
                };
            }
            match call(acc.clone()).await {
                Ok((items, meta)) => {
                    if let Ok(encoded) = serde_json::to_string(&items) {
                        client
                            .cache_put_tiered(user_id, &acc.name, &items_tool, &args, encoded, None)
                            .await;
                    }
                    Ok((acc.name, items, meta))
                }
                Err(e) => Err((acc.name, e)),
            }
        });
    }
    let mut per_account: Vec<(String, Vec<Value>)> = Vec::new();
    let mut account_errors = serde_json::Map::new();
    let mut account_meta = serde_json::Map::new();
    let mut first_err: Option<AgentError> = None;
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok((name, items, meta))) => {
                if !meta.is_null() {
                    account_meta.insert(name.clone(), meta);
                }
                per_account.push((name, items))
            }
            Ok(Err((name, e))) => {
                // AgentError's Display never carries a token
                // (AGENTS.md §6): Upstream bodies are server
                // replies, all other variants are static hints.
                account_errors.insert(name, Value::String(e.to_string()));
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(join_err) => {
                let msg = format!("github fan-out task failed: {join_err}");
                account_errors.insert("<internal>".to_string(), Value::String(msg.clone()));
                if first_err.is_none() {
                    first_err = Some(AgentError::AgentFailed(msg));
                }
            }
        }
    }
    if per_account.is_empty() {
        return Err(first_err.unwrap_or_else(|| {
            AgentError::AgentFailed("github fan-out: no account configured".into())
        }));
    }
    let mut merged = nagent_github::merge_tagged(per_account, sort_key);
    merged.truncate(limit.max(1));
    Ok((merged, account_errors, account_meta))
}

/// Shared confirmation reason for every `github_*` tool. The
/// reason names the tool and the resolved account(s) so the
/// approval card is specific — never the token.
pub(crate) fn confirm_reason(tool: &str) -> ConfirmationDecision {
    confirm_reason_for(tool, None)
}

/// Confirmation reason naming the account selection (`Some` =
/// explicit name or `"all"`).
pub(crate) fn confirm_reason_for(tool: &str, account: Option<&str>) -> ConfirmationDecision {
    let target = match account {
        None => "the default GitHub account".to_string(),
        Some(nagent_github::ALL_ACCOUNTS) => "every configured GitHub account".to_string(),
        Some(name) => format!("the GitHub account `{name}`"),
    };
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` reads the user's GitHub data ({target}) through the GitHub API with \
             their personal access token. The user must explicitly confirm in chat before \
             this call runs. Wait for the user to click \"Autoriser\" in the chat UI; the \
             tool will execute on their next message and you will see its result then.",
        ),
    }
}

/// Confirmation reason for a **write** tool (plan 1796658886857
/// §4.2 P1-2). Unlike the read tools, the card must say what will
/// be created and where, because the effect is public and cannot
/// be undone by re-reading. `action` is a short human phrase built
/// from the args (e.g. ``create the issue `Fix x` in `o/r` ``);
/// it never includes a credential.
pub(crate) fn confirm_write_reason(
    tool: &str,
    account: Option<&str>,
    action: &str,
) -> ConfirmationDecision {
    let target = match account {
        None => "the default GitHub account".to_string(),
        Some(nagent_github::ALL_ACCOUNTS) => "every configured GitHub account".to_string(),
        Some(name) => format!("the GitHub account `{name}`"),
    };
    ConfirmationDecision::NeedsConfirmation {
        reason: format!(
            "`{tool}` WILL WRITE to GitHub: it would {action} using {target}. This creates a \
             public artifact on the user's repository and cannot be undone by the agent. \
             Writes are never granted permanently — the user must confirm this call in chat \
             each time. Wait for the click on \\\"Autoriser\\\"; the tool runs on their next message.",
        ),
    }
}

/// Parse the `limit` argument: default `default`, clamped to
/// `[1, cfg.max_items]`.
pub(crate) fn parse_limit(args: &Value, cfg: &GithubAgentConfig, default: usize) -> usize {
    args.get("limit")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(default)
        .min(cfg.max_items)
        .max(1)
}

/// Parse an enum-ish string argument against an allow-list.
/// Returns `default` when absent; `InvalidArguments` when the
/// value is not one of `allowed`.
pub(crate) fn parse_enum(
    args: &Value,
    key: &str,
    allowed: &[&str],
    default: &str,
) -> Result<String, AgentError> {
    match args.get(key).and_then(|v| v.as_str()) {
        None => Ok(default.to_string()),
        Some(v) if allowed.contains(&v) => Ok(v.to_string()),
        Some(other) => Err(AgentError::InvalidArguments(format!(
            "`{key}` must be one of {}, got `{other}`",
            allowed.join(", ")
        ))),
    }
}

/// Parse a `repo` argument shaped `"owner/repo"` into its two
/// parts, validating the GitHub name rules with the shared
/// [`nagent_github::valid_repo_full_name`] validator (the same one
/// the dashboard repo filter and the probe-repo endpoint use, so
/// a malformed value is rejected identically everywhere).
pub(crate) fn parse_repo(args: &Value) -> Result<(String, String), AgentError> {
    let raw = args.get("repo").and_then(|v| v.as_str()).ok_or_else(|| {
        AgentError::InvalidArguments("`repo` is required, shaped `\"owner/repo\"`".into())
    })?;
    match nagent_github::valid_repo_full_name(raw) {
        Some((owner, repo)) => Ok((owner.to_string(), repo.to_string())),
        None => {
            if raw.contains('/') {
                Err(AgentError::InvalidArguments(format!(
                    "`repo` has an invalid owner/repo name: `{raw}` (allowed: alphanumeric, \
                     `-`, `_`, `.`)"
                )))
            } else {
                Err(AgentError::InvalidArguments(format!(
                    "`repo` must be shaped `\"owner/repo\"`, got `{raw}`"
                )))
            }
        }
    }
}

/// Parse the `number` argument (issue / PR number): a positive
/// integer.
pub(crate) fn parse_number(args: &Value) -> Result<u64, AgentError> {
    args.get("number")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            AgentError::InvalidArguments(
                "`number` is required and must be a positive integer".into(),
            )
        })
}

/// Parse and validate an optional git ref argument (`ref?`,
/// `sha`, `tree?`, …). The value lands in a URL path segment
/// chain, so it is validated **before any network call** against
/// a conservative charset (alphanumeric plus `-` `_` `.` `/`, no
/// leading/trailing `/`, no `..`, no `//`, max 255 chars) — a
/// malformed value can never smuggle a path traversal into the
/// API path. Returns `Ok(None)` when the argument is absent or
/// blank.
pub(crate) fn parse_git_ref(args: &Value, key: &str) -> Result<Option<String>, AgentError> {
    let raw = match args.get(key).and_then(|v| v.as_str()).map(str::trim) {
        None | Some("") => return Ok(None),
        Some(s) => s,
    };
    let valid = raw.len() <= 255
        && !raw.starts_with('/')
        && !raw.ends_with('/')
        && !raw.contains("..")
        && !raw.contains("//")
        && !raw.chars().any(|c| c.is_whitespace() || c.is_control())
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if !valid {
        return Err(AgentError::InvalidArguments(format!(
            "`{key}` is not a valid git ref / sha: `{raw}` (allowed: alphanumeric, `-`, `_`, `.`, `/`)"
        )));
    }
    Ok(Some(raw.to_string()))
}

/// Truncate a JSON string field (`body`, file content, …) to
/// `cap` bytes at a char boundary, appending a marker. Returns
/// the original value when it fits.
pub(crate) fn cap_text(value: &Value, cap: usize) -> Value {
    match value {
        Value::String(s) => Value::String(client::truncate(s, cap)),
        other => other.clone(),
    }
}

pub(crate) fn login_of(v: &Value) -> Value {
    v.get("user")
        .and_then(|u| u.get("login"))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(crate) fn label_names(v: &Value) -> Vec<Value> {
    v.get("labels")
        .and_then(|l| l.as_array())
        .map(|arr| arr.iter().filter_map(|l| l.get("name").cloned()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;

/// Loopback HTTP fixture + wire-level tests for the GitHub
/// client: happy path, 404, 401, rate-limit, body cap, base64
/// decode, search-query passthrough, cache, and the AGENTS.md
/// §6 redaction rule (the PAT never appears in an error path).
#[cfg(test)]
mod loopback;
