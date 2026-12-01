//! `GET /api/integrations/github/prs` + `GET /api/integrations/github/prs/:owner/:repo/:number`
//! — the **pure-API** backing endpoints for the "PRs" dashboard tab
//! (plan 1795686864347).
//!
//! Unlike the `github_*` chat tools, these endpoints never go
//! through the LLM: the handler reads the caller's PAT from the
//! per-user vault (decrypting the `github.personal_access_token`
//! row) and the configured repo list (`github.dashboard_repos`, a
//! JSON array of `"owner/repo"` strings), then calls the GitHub
//! REST API through the shared `nagent_github::GithubClient` (the
//! same wire client the chat agents use, extracted into its own
//! crate for exactly this purpose).
//!
//! ## Endpoints
//!
//! - `GET /api/integrations/github/prs?repo=&state=open&limit=&enrich=&refresh=` —
//!   aggregates the PRs of every configured repo (first page of
//!   100 per repo), merges them sorted by `updated_at` desc, and
//!   truncates to `limit` (default 50, clamped to
//!   `[1, max_items]`). `?repo=owner/repo` filters to one repo and
//!   must be one of the configured ones (400 otherwise).
//!   `?enrich=true` attaches a per-PR `ci` object (`state`/`detail`/
//!   `url`, from the head SHA's check-runs — one extra cached call
//!   per returned row, hence opt-in). `?refresh=true` skips the
//!   response-cache reads (fresh values still write through) so a
//!   just-merged PR disappears on Refresh; `state=open` also drops
//!   rows flagged `merged` as defense against a stale cached page.
//!   A repo that answers 404/403 lands in `repo_errors` instead of
//!   failing the whole list.
//! - `GET /api/integrations/github/prs/:owner/:repo/:number` —
//!   single PR detail (diff stats + capped body) for the repo /
//!   number pair; the repo must be configured.
//! - `GET /api/integrations/github/prs/:owner/:repo/:number/ci?refresh=`
//!   — per-PR CI status (`{state, detail, url}`) for the progressive
//!   per-row enrichment of the dashboard's "CI status" checkbox:
//!   reads the cached PR detail for the head SHA, then the per-SHA
//!   check-runs (both cached), so the UI can enrich each row as the
//!   answers arrive without reloading the list.
//! - `GET /api/integrations/github/prs/:owner/:repo/:number/shortcut?refresh=`
//!   — Shortcut story links of one PR: candidate story ids are
//!   extracted from the PR title (`sc-123` / `ch123`), the head
//!   branch name, and the comments of the Shortcut GitHub app
//!   (`shortcut[bot]`); each candidate is then verified against the
//!   Shortcut API (`GET /stories/{id}` → `branches[].pull_requests[]`
//!   must contain this PR's URL) when the `shortcut` vault service is
//!   configured. The composed answer is cached per `(repo, number)`.
//!   Response: `{"data": {"shortcut": {"configured": bool,
//!   "stories": [{"id", "name", "app_url", "verified", "sources":
//!   ["title"|"branch"|"comment"]}]}}}`.
//! - `GET /api/integrations/github/owners` — the picker's owner
//!   list: the user's login, the orgs from `GET /user/orgs`, plus
//!   every owner of an accessible repo (from
//!   `GET /user/repos?visibility=all&affiliation=owner,collaborator,organization_member`),
//!   which is what surfaces orgs with a private membership or
//!   outside-collaborator private repos.
//! - `GET /api/integrations/github/owners/:owner/repos` — one owner's
//!   repos (`pushed` desc, up to 10 pages of 100) from that same
//!   paginated `/user/repos?visibility=all` list, filtered by
//!   `owner.login`. Archived repos are excluded unless
//!   `?include_archived=true`.
//!   All calls are access-scoped upstream, so the picker can only
//!   offer repos the saved PAT can read.
//!
//! ## Hardening
//!
//! - Same egress SSRF pre-flight + `[agents.github].allowlist`
//!   as the chat agents (enforced inside `GithubClient::get`).
//! - The token never lands in an audit row, a log line, or an
//!   error response (AGENTS.md §6): `GithubError` variants carry
//!   only upstream statuses / bodies, and the audit rows use the
//!   `github_api_*` kind prefix (distinct from `github_probe_*`).
//! - One `auth_events` row per call (kind `github_api_prs_<outcome>`
//!   / `github_api_pr_<outcome>`), same plumbing as the probes.
//! - Both endpoints are GET (read-only), so no CSRF token is
//!   required; they sit behind `RequireAuth` like every
//!   `/api/integrations*` route.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use uuid::Uuid;

use nagent_db::NewAuthEvent;
use nagent_github::{GithubClient, GithubError};
use nagent_shortcut::{ShortcutAuth, ShortcutClient};

use crate::auth::error::AuthError;
use crate::auth::AuthUser;
use crate::credentials::crypto::{decrypt, EncryptedSecret};
use crate::credentials::key::CredentialsKey;
use crate::probe::ProbeOutcome;

/// Allowed `state` values for the PR list (clamped server-side).
const PR_STATES: &[&str] = &["open", "closed", "all"];

/// Per-route state. The `GithubClient` is built once at router
/// construction so the reqwest connection pool stays warm across
/// dashboard polls. The `ShortcutClient` backs the per-PR
/// Shortcut-link endpoint (same pattern, built once here so the
/// cross-service handler has both wire clients).
#[derive(Clone)]
pub struct GithubApiState {
    pub store: nagent_db::Db,
    pub key: Arc<CredentialsKey>,
    pub client: GithubClient,
    pub shortcut: ShortcutClient,
}

impl std::fmt::Debug for GithubApiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubApiState")
            .field("store", &self.store)
            .field("key", &"<redacted>")
            .field("client", &self.client)
            .field("shortcut", &self.shortcut)
            .finish()
    }
}

/// Query string for the per-owner repo list.
#[derive(Debug, Deserialize)]
pub struct OwnerReposQuery {
    /// Include archived repositories (default false — the picker
    /// hides them unless its "show archived" box is ticked).
    #[serde(default)]
    pub include_archived: Option<bool>,
    /// `account` selector (plan 1795793328177): a configured account
    /// name or `"default"` (the default — the saved
    /// `default_account` when set); `"all"` merges the lists across
    /// every configured account, deduped.
    #[serde(default)]
    pub account: Option<String>,
}

/// Query string for the PR list.
#[derive(Debug, Deserialize)]
pub struct ListPrsQuery {
    /// Optional `"owner/repo"` filter; must be one of the
    /// configured `dashboard_repos` entries.
    #[serde(default)]
    pub repo: Option<String>,
    /// `open` (default) / `closed` / `all`.
    #[serde(default)]
    pub state: Option<String>,
    /// Page size after the merge; default 50, clamped to
    /// `[1, max_items]`.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Attach a per-PR `ci` object (`state`/`detail`/`url`) fetched
    /// from the head SHA's check-runs — costs up to one extra call
    /// per returned row (cached per SHA), so it is opt-in.
    #[serde(default)]
    pub enrich: Option<bool>,
    /// Skip the response-cache reads for this call (fresh values
    /// still write through) — the UI's Refresh button sets it so a
    /// just-merged PR disappears immediately.
    #[serde(default)]
    pub refresh: Option<bool>,
    /// `account` selector (plan 1795793328177): a configured account
    /// name or `"default"`; `"all"` (the default when absent)
    /// aggregates across every configured account, each repo
    /// resolved to the account that can read it.
    #[serde(default)]
    pub account: Option<String>,
    /// Keep draft PRs in the list. Defaults to `false` — the
    /// dashboard shows ready-to-review work only; the UI's
    /// "Drafts" checkbox opts back in.
    #[serde(default)]
    pub include_drafts: Option<bool>,
}

#[derive(Debug, serde::Serialize)]
struct ApiErrorBody {
    error: String,
}

fn error_response(status: StatusCode, message: String) -> Response {
    (status, Json(ApiErrorBody { error: message })).into_response()
}

/// One `auth_events` row per dashboard call. Kind prefix
/// `github_api` (distinct from `github_probe` / `github_probe_repo`)
/// so operators can tell setup probes from dashboard reads; the
/// `{call}_{outcome}` shape mirrors the probe schema. Never carries
/// the token.
fn write_api_audit(store: &nagent_db::Db, user_id: Uuid, call: &str, outcome: ProbeOutcome) {
    store.admin().events.record(NewAuthEvent {
        user_id: Some(user_id),
        kind: format!("github_api_{call}_{}", outcome.as_str()),
        provider: "github".to_string(),
        target_service: Some("github".to_string()),
        ip: None,
        user_agent: None,
    });
}

/// Read + decrypt one raw `github` vault field. Shared by every
/// helper below.
// See `vault_field_in` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_field(
    state: &GithubApiState,
    user_id: Uuid,
    field: &str,
) -> Result<Option<SecretString>, Response> {
    vault_field_in(state, user_id, "github", field).await
}

/// Read + decrypt one raw vault field of any `service` (`github`,
/// `shortcut`, …). The `shortcut` reads back the per-PR story-link
/// endpoint, which needs the Shortcut credential next to the GitHub
/// one.
// See `vault_field_in` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_field_in(
    state: &GithubApiState,
    user_id: Uuid,
    service: &str,
    field: &str,
) -> Result<Option<SecretString>, Response> {
    let Ok(row) = state
        .store
        .for_user(user_id)
        .credentials()
        .fetch(service, field)
        .await
    else {
        return Ok(None);
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let plaintext = decrypt(
        &state.key,
        &EncryptedSecret {
            nonce: row.nonce,
            ciphertext: row.ciphertext,
        },
    )
    .map_err(|e| {
        tracing::warn!(user = %user_id, service, field, error = %e, "api: vault decrypt failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to decrypt the `{service}` `{field}` field; re-save it in Settings → Integrations"),
        )
    })?;
    Ok(Some(plaintext))
}

/// The caller's Shortcut credential from the `shortcut` vault service:
/// the OAuth `access_token` (Bearer) when present, else the classic
/// `api_token`. `Ok(None)` when the Shortcut integration is not
/// configured at all — the per-PR link endpoint then reports
/// `configured: false` with the unverified GitHub-side candidates.
// See `vault_field_in` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn shortcut_vault_auth(
    state: &GithubApiState,
    user_id: Uuid,
) -> Result<Option<ShortcutAuth>, Response> {
    if let Some(access) = vault_field_in(state, user_id, "shortcut", "access_token").await? {
        if !access.expose_secret().trim().is_empty() {
            return Ok(Some(ShortcutAuth::Bearer(access)));
        }
    }
    match vault_field_in(state, user_id, "shortcut", "api_token").await? {
        Some(token) if !token.expose_secret().trim().is_empty() => {
            Ok(Some(ShortcutAuth::ApiToken(token)))
        }
        _ => Ok(None),
    }
}

/// Shared prelude of the per-PR endpoints: validate
/// `owner/repo`, require it to be one of the configured
/// `dashboard_repos`, and resolve it to the `(account, token)` pair
/// that can read it (persisted `repo_accounts` map, else live
/// resolution — plan 1795793328177). Returns
/// `(full_name, account, token)`.
// See `vault_field_in` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn resolve_pr_context(
    state: &GithubApiState,
    user: &AuthUser,
    owner: &str,
    repo: &str,
) -> Result<(String, String, SecretString), Response> {
    let full = format!("{owner}/{repo}");
    if nagent_github::valid_repo_full_name(&full).is_none() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid `owner/repo` path segment: `{full}`"),
        ));
    }
    let repos = vault_repos(state, user.id).await?;
    if !repos.iter().any(|r| r == &full) {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            format!("`{full}` is not in your configured dashboard repositories"),
        ));
    }
    let accounts = vault_accounts(state, user.id).await?;
    let persisted = vault_repo_accounts_map(state, user.id).await;
    let refs: Vec<nagent_github::AccountToken<'_>> = accounts
        .iter()
        .map(|(name, token)| nagent_github::AccountToken { name, token })
        .collect();
    let (account_name, token) =
        nagent_github::resolve_repo_account(&state.client, &refs, user.id, &full, Some(&persisted))
            .await
            .map_err(map_github_error)?;
    Ok((full, account_name, token))
}

/// Every configured account as `(name, token)`, default first
/// (plan 1795793328177): `personal_access_token` as `"default"`,
/// then the parsed `github.accounts` blob (cap `max_accounts`).
/// Errors when neither exists (400 — integration not configured).
// See `vault_field` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_accounts(
    state: &GithubApiState,
    user_id: Uuid,
) -> Result<Vec<(String, SecretString)>, Response> {
    Ok(vault_accounts_full(state, user_id)
        .await?
        .into_iter()
        .map(|(n, t, _)| (n, t))
        .collect())
}

/// Every configured account as `(name, token, orgs)`, default first
/// (`personal_access_token` + the saved `default_orgs`), then the
/// parsed `github.accounts` blob (cap `max_accounts`). The `orgs`
/// list is what the repo picker exposes for that account.
// See `vault_field` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_accounts_full(
    state: &GithubApiState,
    user_id: Uuid,
) -> Result<Vec<(String, SecretString, Vec<String>)>, Response> {
    use secrecy::ExposeSecret;
    let mut out: Vec<(String, SecretString, Vec<String>)> = Vec::new();
    if let Some(pat) = vault_field(state, user_id, "personal_access_token").await? {
        out.push((
            nagent_github::DEFAULT_ACCOUNT_NAME.to_string(),
            pat,
            vault_default_orgs(state, user_id).await,
        ));
    }
    if let Some(blob) = vault_field(state, user_id, "accounts").await? {
        let defs =
            nagent_github::parse_accounts(blob.expose_secret(), state.client.cfg.max_accounts)
                .map_err(|e| error_response(StatusCode::BAD_REQUEST, e.to_string()))?;
        for def in defs {
            out.push((def.name, def.token, def.orgs));
        }
    }
    if out.is_empty() {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "the GitHub integration is not configured; save a personal access token in \
             Settings → Integrations → GitHub first"
                .into(),
        ));
    }
    Ok(out)
}

/// The caller's `github.default_orgs` vault field: the org logins
/// the `default` account (the personal access token) is responsible
/// for. Parsed leniently — a corrupt blob yields an empty list.
async fn vault_default_orgs(state: &GithubApiState, user_id: Uuid) -> Vec<String> {
    use secrecy::ExposeSecret;
    match vault_field(state, user_id, "default_orgs").await {
        Ok(Some(v)) => serde_json::from_str::<Vec<String>>(v.expose_secret())
            .ok()
            .and_then(|orgs| nagent_github::normalize_orgs(&orgs).ok())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `(account, orgs)` pairs for every configured account, default
/// first — the input of [`nagent_github::account_for_owner`].
// See `vault_field` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_account_orgs(
    state: &GithubApiState,
    user_id: Uuid,
) -> Result<Vec<(String, Vec<String>)>, Response> {
    Ok(vault_accounts_full(state, user_id)
        .await?
        .into_iter()
        .map(|(n, _, orgs)| (n, orgs))
        .collect())
}

/// The saved `github.username` (the default account's GitHub login),
/// if any — the picker's "self" owner is always served by the
/// `default` account.
async fn vault_username(state: &GithubApiState, user_id: Uuid) -> Option<String> {
    use secrecy::ExposeSecret;
    match vault_field(state, user_id, "username").await {
        Ok(Some(v)) => {
            let s = v.expose_secret().trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        }
        _ => None,
    }
}

/// The caller's `github.default_account` vault field, defaulting to
/// `"default"`. Names only — never a token.
async fn vault_default_account_name(state: &GithubApiState, user_id: Uuid) -> String {
    use secrecy::ExposeSecret;
    match vault_field(state, user_id, "default_account").await {
        Ok(Some(v)) => {
            let s = v.expose_secret().trim().to_string();
            if s.is_empty() {
                nagent_github::DEFAULT_ACCOUNT_NAME.to_string()
            } else {
                s
            }
        }
        _ => nagent_github::DEFAULT_ACCOUNT_NAME.to_string(),
    }
}

/// Resolve one account by name (or `"default"`); 400 when unknown.
/// The error lists the configured account **names** only — never
/// tokens (AGENTS.md §6).
// See `vault_field` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_account_by_name(
    state: &GithubApiState,
    user_id: Uuid,
    name: &str,
) -> Result<(String, SecretString), Response> {
    let accounts = vault_accounts(state, user_id).await?;
    let known = accounts
        .iter()
        .map(|(n, _)| n.clone())
        .collect::<Vec<_>>()
        .join(", ");
    accounts
        .into_iter()
        .find(|(n, _)| n == name)
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                format!("unknown GitHub account `{name}` (configured accounts: {known})"),
            )
        })
}

/// The persisted `github.repo_accounts` map
/// (`"owner/repo" → account name`), parsed leniently (a corrupt blob
/// yields an empty map — live resolution re-derives it).
async fn vault_repo_accounts_map(
    state: &GithubApiState,
    user_id: Uuid,
) -> std::collections::HashMap<String, String> {
    use secrecy::ExposeSecret;
    match vault_field(state, user_id, "repo_accounts").await {
        Ok(Some(blob)) => {
            serde_json::from_str::<std::collections::HashMap<String, String>>(blob.expose_secret())
                .unwrap_or_default()
        }
        _ => std::collections::HashMap::new(),
    }
}

/// Read + decrypt + parse the caller's `github.dashboard_repos`
/// vault field: a JSON array of `"owner/repo"` strings. Entries
/// are validated with the shared
/// [`nagent_github::valid_repo_full_name`], deduplicated, and
/// capped at [`nagent_github::MAX_DASHBOARD_REPOS`]. A missing or
/// unparsable field yields an empty list (the dashboard then shows
/// an empty table, not an error).
// See `vault_field` for why the `Response` error variant is not boxed.
#[allow(clippy::result_large_err)]
async fn vault_repos(state: &GithubApiState, user_id: Uuid) -> Result<Vec<String>, Response> {
    let Ok(Some(row)) = state
        .store
        .for_user(user_id)
        .credentials()
        .fetch("github", "dashboard_repos")
        .await
    else {
        return Ok(Vec::new());
    };
    let plaintext = decrypt(
        &state.key,
        &EncryptedSecret {
            nonce: row.nonce,
            ciphertext: row.ciphertext,
        },
    )
    .map_err(|e| {
        tracing::warn!(user = %user_id, error = %e, "github api: dashboard_repos decrypt failed");
        error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to decrypt the dashboard repo list; re-save it in Settings → Integrations"
                .into(),
        )
    })?;
    let text = plaintext.expose_secret();
    let parsed: serde_json::Value = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
    let mut repos: Vec<String> = Vec::new();
    if let Some(arr) = parsed.as_array() {
        for entry in arr {
            let Some(s) = entry.as_str() else { continue };
            if nagent_github::valid_repo_full_name(s).is_none() {
                continue;
            }
            if !repos.iter().any(|r| r == s) {
                repos.push(s.to_string());
            }
            if repos.len() >= nagent_github::MAX_DASHBOARD_REPOS {
                break;
            }
        }
    }
    Ok(repos)
}

/// Map a wire-client error onto an HTTP response. The messages
/// never contain the token — `GithubError` variants only carry
/// upstream statuses / (truncated) reply bodies.
fn map_github_error(e: GithubError) -> Response {
    match e {
        GithubError::Unauthorized(msg) => error_response(StatusCode::UNAUTHORIZED, msg),
        GithubError::RateLimited { hint } => error_response(StatusCode::TOO_MANY_REQUESTS, hint),
        GithubError::Upstream { status, body } => {
            if status == 404 {
                error_response(StatusCode::NOT_FOUND, format!("not found: {body}"))
            } else {
                error_response(
                    StatusCode::BAD_GATEWAY,
                    format!("GitHub returned HTTP {status}: {body}"),
                )
            }
        }
        GithubError::SandboxDenied(msg) => error_response(StatusCode::FORBIDDEN, msg),
        GithubError::InvalidArguments(msg) => error_response(StatusCode::BAD_REQUEST, msg),
        GithubError::ResponseExceeded { budget } => error_response(
            StatusCode::BAD_GATEWAY,
            format!("GitHub response exceeded the {budget}-byte budget"),
        ),
        GithubError::Transport(msg) => error_response(StatusCode::BAD_GATEWAY, msg),
    }
}

fn audit_outcome(e: &GithubError) -> ProbeOutcome {
    match e {
        GithubError::Unauthorized(_) => ProbeOutcome::AuthRejected,
        GithubError::RateLimited { .. } => ProbeOutcome::UpstreamError,
        GithubError::SandboxDenied(_) => ProbeOutcome::ValidationFailed,
        GithubError::InvalidArguments(_) => ProbeOutcome::BadRequest,
        _ => ProbeOutcome::UpstreamError,
    }
}

/// `GET /api/integrations/github/prs?repo=&state=open&limit=&enrich=&refresh=&account=&include_drafts=`
///
/// `?account=` (plan 1795793328177): absent or `all` aggregates
/// across every configured account (each `dashboard_repos` entry
/// resolved to the account that can read it via the persisted
/// `repo_accounts` map, else live resolution; rows tagged
/// `"account"`); a name or `"default"` restricts the list to that
/// one account.
pub async fn list_prs(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Query(q): Query<ListPrsQuery>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("prs", user.id);
    let repos = match vault_repos(&state, user.id).await {
        Ok(r) => r,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "prs", ProbeOutcome::UpstreamError);
            return Ok(resp);
        }
    };
    let state_param = match q.state.as_deref() {
        None | Some("") => "open".to_string(),
        Some(s) if PR_STATES.contains(&s) => s.to_string(),
        Some(other) => {
            write_api_audit(&state.store, user.id, "prs", ProbeOutcome::BadRequest);
            return Ok(error_response(
                StatusCode::BAD_REQUEST,
                format!(
                    "`state` must be one of {}, got `{other}`",
                    PR_STATES.join(", ")
                ),
            ));
        }
    };
    let filter = match q.repo.as_deref() {
        None | Some("") => None,
        Some(r) => {
            if nagent_github::valid_repo_full_name(r).is_none() {
                write_api_audit(&state.store, user.id, "prs", ProbeOutcome::BadRequest);
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("`repo` must be shaped `\"owner/repo\"`, got `{r}`"),
                ));
            }
            if !repos.iter().any(|c| c == r) {
                write_api_audit(&state.store, user.id, "prs", ProbeOutcome::BadRequest);
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("`{r}` is not in your configured dashboard repositories"),
                ));
            }
            Some(r)
        }
    };
    let account_param = q
        .account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match account_param {
        // `all` (or absent) — cross-account aggregation.
        None | Some(nagent_github::ALL_ACCOUNTS) => {
            let accounts = match vault_accounts(&state, user.id).await {
                Ok(a) => a,
                Err(resp) => {
                    write_api_audit(&state.store, user.id, "prs", ProbeOutcome::BadRequest);
                    return Ok(resp);
                }
            };
            let repo_accounts = vault_repo_accounts_map(&state, user.id).await;
            let refs: Vec<nagent_github::AccountToken<'_>> = accounts
                .iter()
                .map(|(name, token)| nagent_github::AccountToken { name, token })
                .collect();
            let query = nagent_github::MultiDashboardPrsQuery {
                repos: &repos,
                filter,
                state: &state_param,
                limit: q.limit.unwrap_or(50),
                enrich: q.enrich.unwrap_or(false),
                refresh: q.refresh.unwrap_or(false),
                include_drafts: q.include_drafts.unwrap_or(false),
                repo_accounts: Some(&repo_accounts),
            };
            match nagent_github::list_dashboard_prs_multi(&state.client, &refs, user.id, &query)
                .await
            {
                Ok(mut data) => {
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert(
                            "account".into(),
                            serde_json::json!(nagent_github::ALL_ACCOUNTS),
                        );
                    }
                    write_api_audit(&state.store, user.id, "prs", ProbeOutcome::Ok);
                    Ok(Json(serde_json::json!({ "data": data })).into_response())
                }
                Err(e) => {
                    let outcome = audit_outcome(&e);
                    write_api_audit(&state.store, user.id, "prs", outcome);
                    Ok(map_github_error(e))
                }
            }
        }
        // One named account.
        Some(name) => {
            let (account_name, token) = match vault_account_by_name(&state, user.id, name).await {
                Ok(a) => a,
                Err(resp) => {
                    write_api_audit(&state.store, user.id, "prs", ProbeOutcome::BadRequest);
                    return Ok(resp);
                }
            };
            let query = nagent_github::DashboardPrsQuery {
                repos: &repos,
                filter,
                state: &state_param,
                limit: q.limit.unwrap_or(50),
                enrich: q.enrich.unwrap_or(false),
                refresh: q.refresh.unwrap_or(false),
                include_drafts: q.include_drafts.unwrap_or(false),
            };
            match nagent_github::list_dashboard_prs(
                &state.client,
                &token,
                user.id,
                &account_name,
                &query,
            )
            .await
            {
                Ok(mut data) => {
                    if let Some(obj) = data.as_object_mut() {
                        obj.insert("account".into(), serde_json::json!(account_name));
                    }
                    write_api_audit(&state.store, user.id, "prs", ProbeOutcome::Ok);
                    Ok(Json(serde_json::json!({ "data": data })).into_response())
                }
                Err(e) => {
                    let outcome = audit_outcome(&e);
                    write_api_audit(&state.store, user.id, "prs", outcome);
                    Ok(map_github_error(e))
                }
            }
        }
    }
}

/// `GET /api/integrations/github/prs/:owner/:repo/:number`
///
/// The repo is resolved to the account that can read it (persisted
/// `repo_accounts` map, else live probing across accounts — plan
/// 1795793328177), and the response carries the resolved
/// `"account"` name.
pub async fn get_pr(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Path((owner, repo, number)): Path<(String, String, u64)>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("pr", user.id);
    let (full, account_name, token) = match resolve_pr_context(&state, &user, &owner, &repo).await {
        Ok(v) => v,
        Err(resp) => {
            let outcome = if resp.status() == StatusCode::BAD_REQUEST {
                ProbeOutcome::BadRequest
            } else {
                ProbeOutcome::UpstreamError
            };
            write_api_audit(&state.store, user.id, "pr", outcome);
            return Ok(resp);
        }
    };
    let Some((owner, repo)) = nagent_github::valid_repo_full_name(&full) else {
        write_api_audit(&state.store, user.id, "pr", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid `owner/repo` path segment: `{full}`"),
        ));
    };
    let pq = nagent_github::PrQuery {
        client: &state.client,
        token: &token,
        user_id: user.id,
        account: &account_name,
        owner,
        repo,
        number,
        refresh: false,
    };
    match nagent_github::get_pr_detail(&pq).await {
        Ok(mut data) => {
            // The dashboard detail is not LLM-facing, but cap the
            // body anyway so a huge PR body never lands in a
            // single JSON response unbounded.
            if let Some(body) = data.get("body").and_then(|b| b.as_str()) {
                let capped = nagent_github::truncate(body, state.client.cfg.max_body_bytes);
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("body".into(), serde_json::Value::String(capped));
                }
            }
            if let Some(obj) = data.as_object_mut() {
                obj.insert("account".into(), serde_json::json!(account_name));
            }
            write_api_audit(&state.store, user.id, "pr", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({ "data": { "pr": data } })).into_response())
        }
        Err(e) => {
            let outcome = audit_outcome(&e);
            write_api_audit(&state.store, user.id, "pr", outcome);
            Ok(map_github_error(e))
        }
    }
}

/// Query string shared by the per-PR enrichment endpoints.
#[derive(Debug, Deserialize)]
pub struct PrEnrichQuery {
    /// Skip the response-cache reads for this call (fresh values
    /// still write through) — the UI's Refresh button sets it.
    #[serde(default)]
    pub refresh: Option<bool>,
}

/// Cache-tool name for the composed per-PR Shortcut-link answer.
const API_PR_SHORTCUT_TOOL: &str = "api_pr_shortcut";

/// Merge the story-id candidates found in the PR title, the head
/// branch name, and the Shortcut app's comments into one deduped
/// `(id, sources)` list (sorted by id; sources in a stable
/// title → branch → comment order).
fn merge_story_candidates(
    title_ids: &[u64],
    branch_ids: &[u64],
    comment_ids: &[u64],
) -> Vec<(u64, Vec<&'static str>)> {
    let mut map: std::collections::BTreeMap<u64, Vec<&'static str>> =
        std::collections::BTreeMap::new();
    for id in title_ids {
        map.entry(*id).or_default().push("title");
    }
    for id in branch_ids {
        map.entry(*id).or_default().push("branch");
    }
    for id in comment_ids {
        map.entry(*id).or_default().push("comment");
    }
    map.into_iter().collect()
}

/// `GET /api/integrations/github/prs/:owner/:repo/:number/ci?refresh=`
///
/// Per-PR CI status for the dashboard's progressive per-row
/// enrichment: composes the cached PR detail (head SHA) with the
/// per-SHA check-runs lookup, and attaches the PR's `/checks` URL.
/// Audit kind: `github_api_pr_ci_<outcome>`.
pub async fn get_pr_ci(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Path((owner, repo, number)): Path<(String, String, u64)>,
    Query(q): Query<PrEnrichQuery>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("pr_ci", user.id);
    let refresh = q.refresh.unwrap_or(false);
    let (full, account, token) = match resolve_pr_context(&state, &user, &owner, &repo).await {
        Ok(v) => v,
        Err(resp) => {
            let outcome = if resp.status() == StatusCode::BAD_REQUEST {
                ProbeOutcome::BadRequest
            } else {
                ProbeOutcome::UpstreamError
            };
            write_api_audit(&state.store, user.id, "pr_ci", outcome);
            return Ok(resp);
        }
    };
    let Some((owner, repo)) = nagent_github::valid_repo_full_name(&full) else {
        write_api_audit(&state.store, user.id, "pr_ci", ProbeOutcome::BadRequest);
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid `owner/repo` path segment: `{full}`"),
        ));
    };
    let pq = nagent_github::PrQuery {
        client: &state.client,
        token: &token,
        user_id: user.id,
        account: &account,
        owner,
        repo,
        number,
        refresh,
    };
    match nagent_github::pr_ci_status(&pq).await {
        Ok(ci) => {
            write_api_audit(&state.store, user.id, "pr_ci", ProbeOutcome::Ok);
            Ok(Json(serde_json::json!({
                "data": { "repo": full, "number": number, "account": account, "ci": ci }
            }))
            .into_response())
        }
        Err(e) => {
            let outcome = audit_outcome(&e);
            write_api_audit(&state.store, user.id, "pr_ci", outcome);
            Ok(map_github_error(e))
        }
    }
}

/// `GET /api/integrations/github/prs/:owner/:repo/:number/shortcut?refresh=`
///
/// Shortcut story links of one PR. Candidate story ids come from the
/// PR title (`sc-123` / `ch123`), the head branch name, and the
/// comments posted by the Shortcut GitHub app (`shortcut[bot]`,
/// detected via `user.type == "Bot"` + login prefix). When the
/// `shortcut` vault service is configured, each candidate is verified
/// against `GET /stories/{id}`: the story's
/// `branches[].pull_requests[]` must contain this PR's URL
/// (`verified: true`). The composed answer is cached per
/// `(account, repo, number)`; `?refresh=true` skips the cache read.
/// Audit kind: `github_api_pr_shortcut_<outcome>`. The Shortcut token
/// never lands in a response, an audit row, or a log line (AGENTS.md
/// §6).
pub async fn get_pr_shortcut(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Path((owner, repo, number)): Path<(String, String, u64)>,
    Query(q): Query<PrEnrichQuery>,
) -> Result<Response, AuthError> {
    let _timer = crate::credentials::api_timing::ApiCallTimer::start("pr_shortcut", user.id);
    let refresh = q.refresh.unwrap_or(false);
    let (full, account, token) = match resolve_pr_context(&state, &user, &owner, &repo).await {
        Ok(v) => v,
        Err(resp) => {
            let outcome = if resp.status() == StatusCode::BAD_REQUEST {
                ProbeOutcome::BadRequest
            } else {
                ProbeOutcome::UpstreamError
            };
            write_api_audit(&state.store, user.id, "pr_shortcut", outcome);
            return Ok(resp);
        }
    };
    let Some((owner, name)) = nagent_github::valid_repo_full_name(&full) else {
        write_api_audit(
            &state.store,
            user.id,
            "pr_shortcut",
            ProbeOutcome::BadRequest,
        );
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid `owner/repo` path segment: `{full}`"),
        ));
    };
    let args = serde_json::json!({ "repo": full, "number": number });
    if !refresh {
        if let Some(cached) = state
            .client
            .cache_get_tiered(user.id, &account, API_PR_SHORTCUT_TOOL, &args)
            .await
        {
            tracing::debug!(user_id = %user.id, "github api cache hit");
            write_api_audit(&state.store, user.id, "pr_shortcut", ProbeOutcome::Ok);
            return match serde_json::from_str::<serde_json::Value>(&cached) {
                Ok(data) => Ok(Json(serde_json::json!({ "data": data })).into_response()),
                Err(_) => Ok(error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "corrupt cached shortcut-link payload".into(),
                )),
            };
        }
    }
    let pq = nagent_github::PrQuery {
        client: &state.client,
        token: &token,
        user_id: user.id,
        account: &account,
        owner,
        repo: name,
        number,
        refresh,
    };
    let detail = match nagent_github::get_pr_detail(&pq).await {
        Ok(d) => d,
        Err(e) => {
            let outcome = audit_outcome(&e);
            write_api_audit(&state.store, user.id, "pr_shortcut", outcome);
            return Ok(map_github_error(e));
        }
    };
    let title = detail.get("title").and_then(|t| t.as_str()).unwrap_or("");
    let head_ref = detail
        .get("head_ref")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    let html_url = detail
        .get("html_url")
        .and_then(|u| u.as_str())
        .unwrap_or("");
    let title_ids = nagent_github::extract_shortcut_story_ids(title);
    let branch_ids = nagent_github::extract_shortcut_story_ids(head_ref);
    // The Shortcut app's comments carry the story link; a comment
    // fetch failure degrades to "no comment candidates" — it must
    // never fail the whole endpoint.
    let mut comment_ids: Vec<u64> = Vec::new();
    if let Ok(comments) = nagent_github::list_pr_issue_comments(&pq).await {
        for c in &comments {
            if nagent_github::is_shortcut_app_comment(c) {
                if let Some(body) = c.get("body").and_then(|b| b.as_str()) {
                    comment_ids.extend(nagent_github::extract_shortcut_story_ids(body));
                }
            }
        }
    }
    let candidates = merge_story_candidates(&title_ids, &branch_ids, &comment_ids);
    let auth = match shortcut_vault_auth(&state, user.id).await {
        Ok(a) => a,
        Err(resp) => {
            write_api_audit(
                &state.store,
                user.id,
                "pr_shortcut",
                ProbeOutcome::UpstreamError,
            );
            return Ok(resp);
        }
    };
    let mut stories: Vec<serde_json::Value> = Vec::new();
    match &auth {
        Some(auth) => {
            for (id, sources) in &candidates {
                match nagent_shortcut::get_story_raw(&state.shortcut, auth, user.id, *id).await {
                    Ok(story) => {
                        let urls = nagent_shortcut::story_pull_request_urls(&story);
                        let verified = urls
                            .iter()
                            .any(|u| nagent_github::url_matches_pr(u, owner, name, number))
                            || (!html_url.is_empty() && urls.iter().any(|u| u == html_url));
                        let link = nagent_shortcut::project_story_link(&story);
                        stories.push(serde_json::json!({
                            "id": link["id"],
                            "name": link["name"],
                            "app_url": link["app_url"],
                            "verified": verified,
                            "sources": sources,
                        }));
                    }
                    // A deleted / inaccessible story is still a
                    // candidate — just unverified.
                    Err(_) => {
                        stories.push(serde_json::json!({
                            "id": id,
                            "name": serde_json::Value::Null,
                            "app_url": serde_json::Value::Null,
                            "verified": false,
                            "sources": sources,
                            "error": "story not accessible",
                        }));
                    }
                }
            }
        }
        None => {
            for (id, sources) in &candidates {
                stories.push(serde_json::json!({
                    "id": id,
                    "name": serde_json::Value::Null,
                    "app_url": serde_json::Value::Null,
                    "verified": false,
                    "sources": sources,
                }));
            }
        }
    }
    let data = serde_json::json!({
        "shortcut": {
            "configured": auth.is_some(),
            "repo": full,
            "number": number,
            "account": account,
            "candidates": candidates.len(),
            "stories": stories,
        }
    });
    if let Ok(encoded) = serde_json::to_string(&data) {
        state
            .client
            .cache_put_tiered(
                user.id,
                &account,
                API_PR_SHORTCUT_TOOL,
                &args,
                encoded,
                None,
            )
            .await;
    }
    write_api_audit(&state.store, user.id, "pr_shortcut", ProbeOutcome::Ok);
    Ok(Json(serde_json::json!({ "data": data })).into_response())
}

/// `GET /api/integrations/github/owners?account=` — backing the
/// repo picker's owner list.
///
/// - no `account` param: the picker's org-union view — the union of
///   the orgs **selected per account** (`github.default_orgs` for
///   `default`, `orgs` inside each `github.accounts` entry), each
///   tagged with the `account` that will serve its repos, plus the
///   caller's own login (`via: "self"`, served by `default`). No
///   upstream call: the list is exactly what the user selected.
/// - `?account=all`: live fan-out across every configured account,
///   merged + deduped by login (plan 1795793328177).
/// - `?account=<name>` / `"default"`: one account's live owner list.
pub async fn list_owners(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Query(q): Query<OwnerReposQuery>,
) -> Result<Response, AuthError> {
    let account_param = q
        .account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Org-union mode (no `account` param): build the picker's owner
    // list from the per-account org selections — no live GitHub call.
    if account_param.is_none() {
        let orgs = match vault_account_orgs(&state, user.id).await {
            Ok(v) => v,
            Err(resp) => {
                write_api_audit(&state.store, user.id, "owners", ProbeOutcome::BadRequest);
                return Ok(resp);
            }
        };
        let user_login = vault_username(&state, user.id).await.unwrap_or_default();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut owners: Vec<serde_json::Value> = Vec::new();
        if !user_login.is_empty() && seen.insert(user_login.to_ascii_lowercase()) {
            owners.push(serde_json::json!({
                "login": user_login,
                "via": "self",
                "account": nagent_github::DEFAULT_ACCOUNT_NAME,
            }));
        }
        for (account, org_list) in &orgs {
            for org in org_list {
                if seen.insert(org.to_ascii_lowercase()) {
                    owners.push(serde_json::json!({
                        "login": org,
                        "via": "org",
                        "account": account,
                    }));
                }
            }
        }
        write_api_audit(&state.store, user.id, "owners", ProbeOutcome::Ok);
        return Ok(Json(serde_json::json!({
            "data": { "user": user_login, "owners": owners }
        }))
        .into_response());
    }
    let accounts = match vault_accounts(&state, user.id).await {
        Ok(a) => a,
        Err(resp) => {
            write_api_audit(&state.store, user.id, "owners", ProbeOutcome::BadRequest);
            return Ok(resp);
        }
    };
    // Which accounts to query.
    let selected: Vec<(String, SecretString)> = match account_param {
        Some(nagent_github::ALL_ACCOUNTS) => accounts,
        Some(name) => match accounts.iter().find(|(n, _)| n.as_str() == name).cloned() {
            Some(a) => vec![a],
            None => {
                let known = accounts
                    .iter()
                    .map(|(n, _)| n.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                write_api_audit(&state.store, user.id, "owners", ProbeOutcome::BadRequest);
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("unknown GitHub account `{name}` (configured accounts: {known})"),
                ));
            }
        },
        None => {
            // Default: the saved `default_account`, else `"default"`.
            let name = vault_default_account_name(&state, user.id).await;
            match accounts.iter().find(|(n, _)| n == &name).cloned() {
                Some(a) => vec![a],
                None => {
                    write_api_audit(&state.store, user.id, "owners", ProbeOutcome::BadRequest);
                    return Ok(error_response(
                        StatusCode::BAD_REQUEST,
                        format!("the default GitHub account `{name}` is not configured"),
                    ));
                }
            }
        }
    };
    if selected.len() == 1 {
        let (name, token) = &selected[0];
        match nagent_github::list_owners(&state.client, token, user.id, name).await {
            Ok(data) => {
                write_api_audit(&state.store, user.id, "owners", ProbeOutcome::Ok);
                Ok(Json(serde_json::json!({ "data": data })).into_response())
            }
            Err(e) => {
                let outcome = audit_outcome(&e);
                write_api_audit(&state.store, user.id, "owners", outcome);
                Ok(map_github_error(e))
            }
        }
    } else {
        // `all`: fan out and merge, deduped by login.
        let mut payloads = Vec::new();
        let mut first_err: Option<GithubError> = None;
        for (name, token) in &selected {
            match nagent_github::list_owners(&state.client, token, user.id, name).await {
                Ok(v) => payloads.push(v),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        if payloads.is_empty() {
            let e = first_err.expect("at least one account was selected");
            let outcome = audit_outcome(&e);
            write_api_audit(&state.store, user.id, "owners", outcome);
            return Ok(map_github_error(e));
        }
        let data = nagent_github::merge_owners(payloads);
        write_api_audit(&state.store, user.id, "owners", ProbeOutcome::Ok);
        Ok(Json(serde_json::json!({ "data": data })).into_response())
    }
}

/// `GET /api/integrations/github/owners/:owner/repos` — one
/// owner's repos for the picker checkbox list.
pub async fn list_owner_repos(
    State(state): State<GithubApiState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    Path(owner): Path<String>,
    Query(q): Query<OwnerReposQuery>,
) -> Result<Response, AuthError> {
    let include_archived = q.include_archived.unwrap_or(false);
    if !nagent_github::valid_owner_name(&owner) {
        write_api_audit(
            &state.store,
            user.id,
            "owner_repos",
            ProbeOutcome::BadRequest,
        );
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            format!("invalid owner name `{owner}`"),
        ));
    }
    // `?account=`: absent → the owner is resolved to the account that
    // selected it in its orgs list (the caller's own login → the
    // `default` account); `"all"` merges across accounts (deduped by
    // full_name); a name / `"default"` forces that one account.
    let account_param = q
        .account
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let accounts = match vault_accounts(&state, user.id).await {
        Ok(a) => a,
        Err(resp) => {
            write_api_audit(
                &state.store,
                user.id,
                "owner_repos",
                ProbeOutcome::BadRequest,
            );
            return Ok(resp);
        }
    };
    let selected: Vec<(String, SecretString)> = match account_param {
        Some(nagent_github::ALL_ACCOUNTS) => accounts,
        Some(name) => match accounts.iter().find(|(n, _)| n.as_str() == name).cloned() {
            Some(a) => vec![a],
            None => {
                let known = accounts
                    .iter()
                    .map(|(n, _)| n.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                write_api_audit(
                    &state.store,
                    user.id,
                    "owner_repos",
                    ProbeOutcome::BadRequest,
                );
                return Ok(error_response(
                    StatusCode::BAD_REQUEST,
                    format!("unknown GitHub account `{name}` (configured accounts: {known})"),
                ));
            }
        },
        None => {
            // Resolve the owner to the account that selected it: the
            // caller's own login is served by the `default` account,
            // any other owner by the first account whose `orgs` list
            // contains it. No matching account → 404.
            let orgs = match vault_account_orgs(&state, user.id).await {
                Ok(v) => v,
                Err(resp) => {
                    write_api_audit(
                        &state.store,
                        user.id,
                        "owner_repos",
                        ProbeOutcome::BadRequest,
                    );
                    return Ok(resp);
                }
            };
            let self_login = vault_username(&state, user.id).await;
            let resolved = if self_login
                .as_deref()
                .map(|u| u.eq_ignore_ascii_case(&owner))
                .unwrap_or(false)
            {
                Some(nagent_github::DEFAULT_ACCOUNT_NAME.to_string())
            } else {
                nagent_github::account_for_owner(&orgs, &owner).map(str::to_string)
            };
            match resolved {
                Some(name) => match accounts.iter().find(|(n, _)| n == &name).cloned() {
                    Some(a) => vec![a],
                    None => {
                        write_api_audit(
                            &state.store,
                            user.id,
                            "owner_repos",
                            ProbeOutcome::BadRequest,
                        );
                        return Ok(error_response(
                            StatusCode::BAD_REQUEST,
                            format!("the GitHub account `{name}` is not configured"),
                        ));
                    }
                },
                None => {
                    write_api_audit(
                        &state.store,
                        user.id,
                        "owner_repos",
                        ProbeOutcome::BadRequest,
                    );
                    return Ok(error_response(
                        StatusCode::NOT_FOUND,
                        format!(
                            "no configured GitHub account covers `{owner}` — add it to an \
                             account's organization list in Settings → Integrations first"
                        ),
                    ));
                }
            }
        }
    };
    // Single access-scoped source (`/user/repos?visibility=all&affiliation=…`,
    // paginated up to 10 pages, filtered by owner) — covers own repos,
    // org-member repos and
    // outside-collaborator private repos of orgs the user is not a
    // visible member of. An owner the PAT cannot see yields an empty
    // list (GitHub enforces visibility upstream).
    if selected.len() == 1 {
        let (name, token) = &selected[0];
        return match nagent_github::list_owner_repos(
            &state.client,
            token,
            user.id,
            name,
            &owner,
            include_archived,
        )
        .await
        {
            Ok(data) => {
                write_api_audit(&state.store, user.id, "owner_repos", ProbeOutcome::Ok);
                Ok(Json(serde_json::json!({ "data": data })).into_response())
            }
            Err(e) => {
                let outcome = audit_outcome(&e);
                write_api_audit(&state.store, user.id, "owner_repos", outcome);
                Ok(map_github_error(e))
            }
        };
    }
    // `all`: fan out and merge, deduped by full_name.
    let mut payloads = Vec::new();
    let mut first_err: Option<GithubError> = None;
    for (name, token) in &selected {
        match nagent_github::list_owner_repos(
            &state.client,
            token,
            user.id,
            name,
            &owner,
            include_archived,
        )
        .await
        {
            Ok(v) => payloads.push(v),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if payloads.is_empty() {
        let e = first_err.expect("at least one account was selected");
        let outcome = audit_outcome(&e);
        write_api_audit(&state.store, user.id, "owner_repos", outcome);
        return Ok(map_github_error(e));
    }
    let data = nagent_github::merge_owner_repos(payloads, &owner);
    write_api_audit(&state.store, user.id, "owner_repos", ProbeOutcome::Ok);
    Ok(Json(serde_json::json!({ "data": data })).into_response())
}

/// Build the GitHub dashboard router subtree. Feature-gated on
/// `github-agent` at the call site, mounted inside the
/// auth-protected subtree next to the setup probe.
pub fn build_github_api_router(state: Arc<crate::AppState>) -> axum::Router<Arc<crate::AppState>> {
    // Same guard as `build_shortcut_api_router`: with no auth /
    // credential resolver (e.g. test apps that mount the full
    // router without wiring credentials) there is no vault to read
    // from, so mount nothing instead of panicking on the key lookup.
    let Some(auth) = state.auth.as_ref() else {
        return axum::Router::new();
    };
    if auth.credential_resolver.is_none() {
        return axum::Router::new();
    }
    let store = auth.store.clone();
    let cfg: nagent_github::GithubConfig = state.config.agents.github.clone().into();
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .expect("github api client must build");
    // The Shortcut wire client backs the per-PR story-link endpoint;
    // built once here so its connection pool stays warm too. Its
    // config is always present in the config layer — when the
    // `shortcut` vault service has no token, the handler just reports
    // `configured: false`.
    let shortcut_cfg: nagent_shortcut::ShortcutConfig = state.config.agents.shortcut.clone().into();
    let shortcut_http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .expect("shortcut api client must build");
    let api_state = GithubApiState {
        store,
        key: state.credential_encryption_key(),
        client: GithubClient::new(cfg, http),
        shortcut: ShortcutClient::new(shortcut_cfg, shortcut_http),
    };
    axum::Router::new()
        .route("/api/integrations/github/prs", axum::routing::get(list_prs))
        .route(
            "/api/integrations/github/prs/:owner/:repo/:number",
            axum::routing::get(get_pr),
        )
        .route(
            "/api/integrations/github/prs/:owner/:repo/:number/ci",
            axum::routing::get(get_pr_ci),
        )
        .route(
            "/api/integrations/github/prs/:owner/:repo/:number/shortcut",
            axum::routing::get(get_pr_shortcut),
        )
        .route(
            "/api/integrations/github/owners",
            axum::routing::get(list_owners),
        )
        .route(
            "/api/integrations/github/owners/:owner/repos",
            axum::routing::get(list_owner_repos),
        )
        .with_state(api_state)
}

#[cfg(test)]
mod tests {
    use super::merge_story_candidates;

    #[test]
    fn merge_story_candidates_dedupes_and_keeps_sources() {
        let merged = merge_story_candidates(&[123, 42], &[42], &[123, 7]);
        assert_eq!(
            merged,
            vec![
                (7, vec!["comment"]),
                (42, vec!["title", "branch"]),
                (123, vec!["title", "comment"]),
            ]
        );
    }

    #[test]
    fn merge_story_candidates_empty_when_no_hits() {
        assert!(merge_story_candidates(&[], &[], &[]).is_empty());
    }
}
