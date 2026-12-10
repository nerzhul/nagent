//! Shared GitHub REST API client.
//!
//! One [`GithubClient`] per consumer shares the caller's
//! `reqwest::Client`, so the connection pool / TLS roots stay
//! warm. The per-call policy still applies: the URL is validated
//! by the egress SSRF pre-flight + hostname allow-list before
//! every request (the allow-list lives in [`crate::GithubConfig`],
//! default `["api.github.com"]`), and the per-call timeout comes
//! from `timeout_ms`.
//!
//! ## Headers
//!
//! Every request carries:
//! - `Authorization: Bearer <personal_access_token>` — the token
//!   is a **parameter** of [`GithubClient::get`], supplied by the
//!   caller (the chat agents resolve it from the vault via
//!   `UserContext::secret`; the server dashboard endpoints read
//!   the vault directly);
//! - `Accept: application/vnd.github+json`,
//! - `X-GitHub-Api-Version: 2022-11-28`,
//! - `User-Agent: nagent-github/<version>` (GitHub rejects
//!   requests without a `User-Agent`).
//!
//! ## Credential redaction (AGENTS.md §6)
//!
//! The token only ever travels inside the `Authorization` header.
//! No code path formats the header (or the token) into an error
//! string, a log line, or a `Debug` output —
//! [`redact_authorization`] is the single helper that knows how
//! to render a header map safely, and the request builder never
//! builds a debug string from the header map at all. The
//! upstream response body is safe to surface (truncated), same
//! "server reply is safe, client credential is not" model as
//! the IMAP `redact_command` rule.
//!
//! ## Error mapping
//!
//! - 401 → [`GithubError::Unauthorized`] with a reconnect hint
//!   (PATs do not expire unless configured to; a 401 means the
//!   token was revoked or wrong).
//! - 403 / 429 with `X-RateLimit-Remaining: 0` →
//!   [`GithubError::RateLimited`] with the `Retry-After` /
//!   `X-RateLimit-Reset` hint.
//! - 404 → [`GithubError::Upstream`] (not found).
//! - any other non-2xx → [`GithubError::Upstream`] with the body
//!   truncated.
//! - transport / parse errors → [`GithubError::Transport`].

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use sha2::{Digest, Sha256};

use nagent_support::egress::{EgressClient, EgressConfig, EgressError};

use crate::cache_store::{CacheStoreKey, CacheStoreRow, GithubCacheStore, global_cache_store};
use crate::{GithubConfig, GithubError};

/// GitHub API version header value pinned by the client.
pub const GITHUB_API_VERSION: &str = "2022-11-28";

/// Default `Accept` header — the JSON REST API.
pub const ACCEPT_JSON: &str = "application/vnd.github+json";

/// `Accept` header for the PR diff endpoint
/// (`GET /repos/{owner}/{repo}/pulls/{n}` returns a unified diff
/// instead of JSON when asked for it).
pub const ACCEPT_DIFF: &str = "application/vnd.github.v3.diff";

/// Hard cap on a raw upstream response body (4 MiB). List
/// endpoints are capped by `per_page`, so this only fires on a
/// pathological response; the JSON parse below never sees a
/// multi-megabyte string.
pub const MAX_RAW_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Cap on the upstream error body surfaced to the caller.
const ERROR_BODY_CAP: usize = 2048;

/// Hard cap on the number of repos in the per-user
/// `dashboard_repos` vault field (plan 1795686864347). Bounds
/// the fan-out of `GET /api/integrations/github/prs`.
pub const MAX_DASHBOARD_REPOS: usize = 50;

/// One cached response: `(fetched_at, payload, etag)`. The etag is
/// the upstream `ETag` of the raw response that produced the
/// payload (L2 revalidation key); `None` when the response carried
/// none.
type CacheEntry = (DateTime<Utc>, String, Option<String>);

/// Cache map keyed by
/// `(user_id, account_name, tool_name, canonical_args_json)` — the
/// account is part of the key so the same tool called through two
/// different tokens never shares a cache entry (plan
/// 1795793328177 §1.3).
type CacheMap = std::collections::HashMap<(uuid::Uuid, String, String, String), CacheEntry>;

/// Repo → account resolution cache entry: `(account_name_or_None_for_negative, fetched_at)`.
/// `None` means "every account answered 404" — negative results are
/// cached too because 404s count against the rate limit.
type RepoAccountEntry = (Option<String>, DateTime<Utc>);

/// Per-account rate-limit state tracked from
/// `X-RateLimit-Remaining` / `X-RateLimit-Reset` response headers.
/// `reset` is a unix epoch second. Used to short-circuit calls when
/// the primary quota is exhausted instead of burning requests
/// (plan 1795894436141 residual §1.3).
#[derive(Debug, Clone, Copy)]
struct RateLimitState {
    remaining: i64,
    reset: i64,
}

/// Parameters of one [`GithubClient::get_cached`] call — grouped
/// so the method signature stays small (clippy
/// `too_many_arguments`). All fields are references / `Copy`, so
/// the struct is `Copy` and callers pass `&CachedGetRequest`.
#[derive(Debug, Clone, Copy)]
pub struct CachedGetRequest<'a> {
    pub token: &'a SecretString,
    pub user_id: uuid::Uuid,
    pub account: &'a str,
    pub tool: &'a str,
    pub args: &'a Value,
    pub path: &'a str,
    pub query: &'a [(String, String)],
    pub accept: &'a str,
}

/// Outcome of [`GithubClient::get_cached`].
#[derive(Debug)]
pub enum GetCached {
    /// Served without any network call — an L1 hit, or an L2 row
    /// that is still live and carries no etag to revalidate.
    Cached { payload: String },
    /// A conditional revalidation answered `304 Not Modified`: the
    /// L2 row's `fetched_at` / `expires_at` were refreshed (free —
    /// 304s are not billed) and the stored payload is served.
    NotModified { payload: String },
    /// A network call happened (plain GET, or a revalidation that
    /// answered 200). `body` is the raw upstream reply (JSON or
    /// text, depending on the `Accept` used); `etag` is the response
    /// `ETag` to persist next to the projected payload.
    Fetched { body: String, etag: Option<String> },
}

/// Shared client behind every GitHub API call. `Clone` is
/// cheap: the cache is an `Arc<Mutex<…>>` and the HTTP client is
/// an `Arc` internally, so cloned handles share both.
#[derive(Clone)]
pub struct GithubClient {
    pub cfg: GithubConfig,
    http: reqwest::Client,
    /// In-process response cache keyed by
    /// `(user_id, account, tool_name, canonical_args_json)`. The
    /// `Mutex` is short-held (read or write one entry), same pattern
    /// as `x_timeline` / `shortcut`.
    cache: Arc<Mutex<CacheMap>>,
    /// In-memory `(user_id, "owner/repo") → account` map used by the
    /// repo-scoped tools and the dashboard to avoid re-probing which
    /// token can read a repo. Populated by successful repo-scoped
    /// calls and by the probe-repo endpoint; TTL = `cache_ttl_secs`.
    repo_accounts: Arc<Mutex<std::collections::HashMap<(uuid::Uuid, String), RepoAccountEntry>>>,
    /// Optional persistent L2 cache store. When `None`, the
    /// process-wide slot installed by [`crate::cache_store::set_global_cache_store`]
    /// is consulted instead (the server wires its DB-backed impl
    /// there at boot).
    cache_store: Option<Arc<dyn GithubCacheStore>>,
    /// Per-`(user_id, account)` rate-limit state, refreshed from
    /// every response's `X-RateLimit-*` headers. Short-circuits
    /// with [`GithubError::RateLimited`] when the remaining quota
    /// hits 0 (plan 1795894436141 residual §1.3).
    rate_limits: Arc<Mutex<std::collections::HashMap<(uuid::Uuid, String), RateLimitState>>>,
}

impl std::fmt::Debug for GithubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubClient")
            .field("cfg", &self.cfg)
            .field("http", &"<reqwest::Client>")
            .field(
                "cache",
                &format!(
                    "<entries={}>",
                    self.cache.lock().map(|g| g.len()).unwrap_or(0)
                ),
            )
            .finish()
    }
}

impl GithubClient {
    pub fn new(cfg: GithubConfig, http: reqwest::Client) -> Self {
        Self {
            cfg,
            http,
            cache: Arc::new(Mutex::new(CacheMap::new())),
            repo_accounts: Arc::new(Mutex::new(std::collections::HashMap::new())),
            cache_store: None,
            rate_limits: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Attach a persistent L2 cache store to this client. When not
    /// called, the client falls back to the process-wide store (see
    /// [`crate::cache_store::set_global_cache_store`]).
    pub fn with_cache_store(mut self, store: Arc<dyn GithubCacheStore>) -> Self {
        self.cache_store = Some(store);
        self
    }

    /// The effective L2 store: this client's own, else the global.
    fn store(&self) -> Option<Arc<dyn GithubCacheStore>> {
        self.cache_store.clone().or_else(global_cache_store)
    }

    fn build_egress(&self) -> EgressClient {
        EgressClient::new(EgressConfig::new(
            self.cfg.timeout_ms,
            true,
            self.cfg.allowlist.clone(),
            MAX_RAW_RESPONSE_BYTES,
            format!(
                "nagent-github/{} (+https://github.com/nagent/nagent)",
                env!("CARGO_PKG_VERSION")
            ),
        ))
    }

    /// Read the cached payload for `(user_id, account, tool, args)`
    /// when it is still fresh (L1 only). `cache_ttl_secs = 0`
    /// always misses.
    pub fn cache_get(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
    ) -> Option<String> {
        self.cache_get_l1(user_id, account, tool, args)
            .map(|(_, payload, _)| payload)
    }

    /// L1 lookup returning the full entry (payload + etag).
    fn cache_get_l1(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
    ) -> Option<(DateTime<Utc>, String, Option<String>)> {
        if self.cfg.cache_ttl_secs == 0 {
            return None;
        }
        let key = cache_key(user_id, account, tool, args);
        let Ok(g) = self.cache.lock() else {
            return None;
        };
        let (fetched_at, payload, etag) = g.get(&key)?;
        let age = Utc::now().signed_duration_since(*fetched_at).num_seconds();
        if age < 0 || age >= self.cfg.cache_ttl_secs as i64 {
            return None;
        }
        Some((*fetched_at, payload.clone(), etag.clone()))
    }

    /// Store `payload` under `(user_id, account, tool, args)` (L1
    /// only, no etag).
    pub fn cache_put(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
        payload: String,
    ) {
        self.cache_put_l1(user_id, account, tool, args, payload, None);
    }

    /// L1 store with an optional etag.
    fn cache_put_l1(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
        payload: String,
        etag: Option<String>,
    ) {
        if self.cfg.cache_ttl_secs == 0 {
            return;
        }
        let key = cache_key(user_id, account, tool, args);
        if let Ok(mut g) = self.cache.lock() {
            g.insert(key, (Utc::now(), payload, etag));
        }
    }

    /// Two-tier read: L1 first, then the persistent L2 store. A
    /// **live** L2 row (regardless of its etag) is served and
    /// repopulates L1. L2 is skipped entirely when
    /// `cache_persist_ttl_secs = 0` (feature disabled).
    pub async fn cache_get_tiered(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
    ) -> Option<String> {
        if let Some(payload) = self.cache_get(user_id, account, tool, args) {
            return Some(payload);
        }
        let row = self
            .l2_row(&CacheStoreKey {
                user_id,
                account,
                tool,
                args_hash: &args_hash(args),
            })
            .await?;
        if row.expires_at > Utc::now() {
            self.cache_put_l1(
                user_id,
                account,
                tool,
                args,
                row.payload.clone(),
                row.etag.clone(),
            );
            return Some(row.payload);
        }
        None
    }

    /// Fetch the raw L2 row (any freshness) — used by
    /// [`GithubClient::get_cached`] to find an etag to revalidate.
    async fn l2_row(&self, key: &CacheStoreKey<'_>) -> Option<CacheStoreRow> {
        if self.cfg.cache_persist_ttl_secs == 0 {
            return None;
        }
        let store = self.store()?;
        store.get(key).await
    }

    /// Two-tier write: L1 (when `cache_ttl_secs > 0`) + L2 (when
    /// `cache_persist_ttl_secs > 0`, with `expires_at =
    /// now + cache_persist_ttl_secs`). `etag` is persisted in both
    /// tiers.
    pub async fn cache_put_tiered(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        tool: &str,
        args: &Value,
        payload: String,
        etag: Option<String>,
    ) {
        self.cache_put_l1(user_id, account, tool, args, payload.clone(), etag.clone());
        if self.cfg.cache_persist_ttl_secs == 0 {
            return;
        }
        if let Some(store) = self.store() {
            let now = Utc::now();
            let expires_at =
                now + chrono::Duration::seconds(self.cfg.cache_persist_ttl_secs as i64);
            store
                .put(
                    &CacheStoreKey {
                        user_id,
                        account,
                        tool,
                        args_hash: &args_hash(args),
                    },
                    &payload,
                    etag.as_deref(),
                    now,
                    expires_at,
                )
                .await;
        }
    }

    /// Short-circuit: when the tracked `X-RateLimit-Remaining` for
    /// `(user_id, account)` is 0 and the reset is still in the
    /// future, return the [`GithubError::RateLimited`] hint without
    /// any network call (plan residual §1.3).
    pub fn rate_limit_short_circuit(
        &self,
        user_id: uuid::Uuid,
        account: &str,
    ) -> Option<GithubError> {
        let Ok(g) = self.rate_limits.lock() else {
            return None;
        };
        let state = *g.get(&(user_id, account.to_string()))?;
        if state.remaining > 0 {
            return None;
        }
        let now = Utc::now().timestamp();
        if state.reset <= now {
            return None;
        }
        let at = DateTime::from_timestamp(state.reset, 0)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| state.reset.to_string());
        Some(GithubError::RateLimited {
            hint: format!(
                "GitHub rate limit exhausted for this account; quota resets at {at} \
                 (tracked from the last response's X-RateLimit headers)"
            ),
        })
    }

    /// Record `X-RateLimit-Remaining` / `X-RateLimit-Reset` from a
    /// response (any status — 403/429 responses carry them too).
    /// Response headers only; never contains the token.
    pub fn record_rate_limit(
        &self,
        user_id: uuid::Uuid,
        account: &str,
        headers: &reqwest::header::HeaderMap,
    ) {
        let remaining = headers
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<i64>().ok());
        let reset = headers
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<i64>().ok());
        if let (Some(remaining), Some(reset)) = (remaining, reset)
            && let Ok(mut g) = self.rate_limits.lock()
        {
            g.insert(
                (user_id, account.to_string()),
                RateLimitState { remaining, reset },
            );
        }
    }

    /// Read the cached repo → account resolution for
    /// `(user_id, "owner/repo")`. Returns `Some(Some(account))` on
    /// a positive hit, `Some(None)` on a cached negative (all
    /// accounts 404'd), `None` on miss / expired.
    pub fn repo_account_get(&self, user_id: uuid::Uuid, repo: &str) -> Option<Option<String>> {
        if self.cfg.cache_ttl_secs == 0 {
            return None;
        }
        let Ok(g) = self.repo_accounts.lock() else {
            return None;
        };
        let (account, fetched_at) = g.get(&(user_id, repo.to_string()))?;
        let age = Utc::now().signed_duration_since(*fetched_at).num_seconds();
        if age < 0 || age >= self.cfg.cache_ttl_secs as i64 {
            return None;
        }
        Some(account.clone())
    }

    /// Cache the repo → account resolution (positive `Some(account)`
    /// or negative `None`).
    pub fn repo_account_put(&self, user_id: uuid::Uuid, repo: &str, account: Option<String>) {
        if self.cfg.cache_ttl_secs == 0 {
            return;
        }
        if let Ok(mut g) = self.repo_accounts.lock() {
            g.insert((user_id, repo.to_string()), (account, Utc::now()));
        }
    }

    /// Perform one authenticated GET against the GitHub REST API
    /// and return the parsed JSON body. `token` is the caller's
    /// PAT (never logged, never formatted into an error); `path`
    /// is the API-relative path starting with `/` (e.g. `/user`);
    /// `query` is a list of `(key, value)` pairs, percent-encoded
    /// by [`build_url`].
    pub async fn get(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Value, GithubError> {
        self.get_raw(token, path, query).await.map(|(v, _)| v)
    }

    /// Like [`GithubClient::get`] but also returns the response
    /// headers — used by the account probe to read
    /// `X-OAuth-Scopes` (safe to display; the token is not).
    pub async fn get_raw(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
    ) -> Result<(Value, reqwest::header::HeaderMap), GithubError> {
        self.get_raw_with_accept(token, path, query, ACCEPT_JSON)
            .await
    }

    /// Like [`GithubClient::get_raw`] but with a caller-supplied
    /// `Accept` header (e.g. [`ACCEPT_DIFF`] for the PR diff).
    pub async fn get_raw_with_accept(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
        accept: &str,
    ) -> Result<(Value, reqwest::header::HeaderMap), GithubError> {
        let (status, headers, body) = self.send(token, path, query, accept).await?;
        let parsed = serde_json::from_str(&body)
            .map_err(|e| GithubError::Transport(format!("github parse (HTTP {status}): {e}")))?;
        Ok((parsed, headers))
    }

    /// Like [`GithubClient::get`] but returns the raw response
    /// body as text — used for endpoints that answer a
    /// non-JSON payload (the PR diff with [`ACCEPT_DIFF`]). The
    /// body is an upstream reply, safe to surface per AGENTS.md
    /// §6.
    pub async fn get_text_with_accept(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
        accept: &str,
    ) -> Result<String, GithubError> {
        let (_status, _headers, body) = self.send(token, path, query, accept).await?;
        Ok(body)
    }

    /// Rate-limit-aware GET: short-circuits with
    /// [`GithubError::RateLimited`] when the tracked quota for
    /// `(user_id, account)` is exhausted, otherwise performs the GET
    /// and records the response's `X-RateLimit-*` headers. Used by
    /// every call site that knows the `(user_id, account)` pair
    /// (dashboard helpers, paginated fan-outs).
    pub async fn get_tracked(
        &self,
        token: &SecretString,
        user_id: uuid::Uuid,
        account: &str,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Value, GithubError> {
        if let Some(e) = self.rate_limit_short_circuit(user_id, account) {
            return Err(e);
        }
        let (status, headers, body) = self
            .send_full(
                token,
                path,
                query,
                ACCEPT_JSON,
                None,
                Some((user_id, account)),
            )
            .await?;
        let _ = status;
        let _ = headers;
        serde_json::from_str(&body)
            .map_err(|e| GithubError::Transport(format!("github parse (HTTP {status}): {e}")))
    }

    /// Conditional GET: sends `If-None-Match: <etag>`. Returns
    /// `Ok(None)` on `304 Not Modified` (the caller serves the
    /// cached payload and refreshes the entry), `Ok(Some((body,
    /// headers)))` on a 200 with the raw body. Rate-limit headers
    /// are recorded under `(user_id, account)` on both paths.
    pub async fn get_conditional(
        &self,
        req: &CachedGetRequest<'_>,
        etag: &str,
    ) -> Result<Option<(String, reqwest::header::HeaderMap)>, GithubError> {
        if let Some(e) = self.rate_limit_short_circuit(req.user_id, req.account) {
            return Err(e);
        }
        let (status, headers, body) = self
            .send_full(
                req.token,
                req.path,
                req.query,
                req.accept,
                Some(etag),
                Some((req.user_id, req.account)),
            )
            .await?;
        if status.as_u16() == 304 {
            return Ok(None);
        }
        Ok(Some((body, headers)))
    }

    /// The full two-tier cached GET used by the `github_*` chat
    /// tools (plan 1795894436141 residual §1):
    ///
    /// 1. rate-limit short-circuit for `(user_id, account)`;
    /// 2. L1 hit → [`GetCached::Cached`];
    /// 3. L2 row with an etag → conditional revalidation
    ///    (`If-None-Match`): `304` → refresh `fetched_at` /
    ///    `expires_at` in L2, repopulate L1, return
    ///    [`GetCached::NotModified`]; `200` → [`GetCached::Fetched`]
    ///    with the new body + etag;
    /// 4. L2 row still live but etag-less → served directly
    ///    ([`GetCached::Cached`]);
    /// 5. no L2 row → plain GET → [`GetCached::Fetched`].
    ///
    /// `body` in [`GetCached::Fetched`] is the **raw** upstream
    /// reply; the caller projects it and persists the projection
    /// with [`GithubClient::cache_put_tiered`]. The payload cached
    /// in both tiers is always the projection, never a credential
    /// (AGENTS.md §6).
    pub async fn get_cached(&self, req: &CachedGetRequest<'_>) -> Result<GetCached, GithubError> {
        let CachedGetRequest {
            token,
            user_id,
            account,
            tool,
            args,
            path,
            query,
            accept,
        } = *req;
        if let Some(e) = self.rate_limit_short_circuit(user_id, account) {
            return Err(e);
        }
        if let Some((_, payload, _)) = self.cache_get_l1(user_id, account, tool, args) {
            return Ok(GetCached::Cached { payload });
        }
        let key = CacheStoreKey {
            user_id,
            account,
            tool,
            args_hash: &args_hash(args),
        };
        if let Some(row) = self.l2_row(&key).await {
            if let Some(etag) = row.etag.clone() {
                match self.get_conditional(req, &etag).await? {
                    None => {
                        // 304: refresh the L2 entry for free and
                        // serve the stored projection.
                        let now = Utc::now();
                        let expires_at =
                            now + chrono::Duration::seconds(self.cfg.cache_persist_ttl_secs as i64);
                        if let Some(store) = self.store() {
                            store.touch(&key, now, expires_at).await;
                        }
                        self.cache_put_l1(
                            user_id,
                            account,
                            tool,
                            args,
                            row.payload.clone(),
                            Some(etag),
                        );
                        tracing::debug!(tool, account, "github L2 revalidated (304)");
                        return Ok(GetCached::NotModified {
                            payload: row.payload,
                        });
                    }
                    Some((body, headers)) => {
                        let new_etag = etag_of(&headers);
                        return Ok(GetCached::Fetched {
                            body,
                            etag: new_etag,
                        });
                    }
                }
            } else if row.expires_at > Utc::now() {
                // Live L2 row without an etag: nothing to
                // revalidate against, serve it directly.
                self.cache_put_l1(user_id, account, tool, args, row.payload.clone(), None);
                return Ok(GetCached::Cached {
                    payload: row.payload,
                });
            }
            // Expired etag-less row: fall through to a plain GET.
        }
        let (status, headers, body) = self
            .send_full(token, path, query, accept, None, Some((user_id, account)))
            .await?;
        let _ = status;
        Ok(GetCached::Fetched {
            body,
            etag: etag_of(&headers),
        })
    }

    /// Shared request path for every GET variant: egress
    /// validation, authenticated send, status / rate-limit
    /// mapping. Returns `(status, response headers, body text)`
    /// on success. The token only ever travels inside the
    /// `Authorization` header; no error path formats it.
    async fn send(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
        accept: &str,
    ) -> Result<(reqwest::StatusCode, reqwest::header::HeaderMap, String), GithubError> {
        self.send_full(token, path, query, accept, None, None).await
    }

    /// Full request path: like [`Self::send`] but optionally sends
    /// `If-None-Match: <etag>` (conditional revalidation — a `304`
    /// is returned as `Ok((304, …))` instead of an error) and
    /// optionally records the response's rate-limit headers under
    /// `(user_id, account)` (`rl`). `304` bodies are empty; the
    /// caller serves the cached payload instead.
    async fn send_full(
        &self,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
        accept: &str,
        if_none_match: Option<&str>,
        rl: Option<(uuid::Uuid, &str)>,
    ) -> Result<(reqwest::StatusCode, reqwest::header::HeaderMap, String), GithubError> {
        self.send_method(
            reqwest::Method::GET,
            None,
            token,
            path,
            query,
            accept,
            if_none_match,
            rl,
        )
        .await
    }

    /// Authenticated `POST` with a JSON body — the only write verb
    /// the GitHub tools use. Returns `(status, headers, body)` like
    /// the GET path so callers share the same projection style.
    /// Never cached: a write must always reach the API.
    pub async fn post(
        &self,
        token: &SecretString,
        path: &str,
        body: &Value,
    ) -> Result<Value, GithubError> {
        let (status, _headers, text) = self
            .send_method(
                reqwest::Method::POST,
                Some(body),
                token,
                path,
                &[],
                ACCEPT_JSON,
                None,
                None,
            )
            .await?;
        serde_json::from_str(&text)
            .map_err(|e| GithubError::Transport(format!("github parse (HTTP {status}): {e}")))
    }

    /// Method-aware request path: egress validation, authenticated
    /// send, optional JSON body, status / rate-limit mapping.
    #[allow(clippy::too_many_arguments)]
    async fn send_method(
        &self,
        method: reqwest::Method,
        json_body: Option<&Value>,
        token: &SecretString,
        path: &str,
        query: &[(String, String)],
        accept: &str,
        if_none_match: Option<&str>,
        rl: Option<(uuid::Uuid, &str)>,
    ) -> Result<(reqwest::StatusCode, reqwest::header::HeaderMap, String), GithubError> {
        let url = build_url(&self.cfg.base_url, path, query);

        // SSRF pre-flight + hostname allow-list, same posture as
        // `x_timeline`. The allow-list defaults to
        // `["api.github.com"]`; GHES deployments override both
        // `base_url` and `allowlist`.
        let egress = self.build_egress();
        let validated = egress.validate(&url).await.map_err(map_egress_error)?;

        let mut req = self
            .http
            .request(method, validated.url.as_str())
            .timeout(std::time::Duration::from_millis(self.cfg.timeout_ms))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", token.expose_secret()),
            )
            .header(reqwest::header::ACCEPT, accept)
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header(
                reqwest::header::USER_AGENT,
                format!("nagent-github/{}", env!("CARGO_PKG_VERSION")),
            );
        if let Some(body) = json_body {
            req = req.json(body);
        }
        if let Some(etag) = if_none_match {
            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let resp = req
            .send()
            .await
            // reqwest's error Display carries the URL but never
            // the request headers, so the token cannot leak here.
            .map_err(|e| GithubError::Transport(e.to_string()))?;

        let status = resp.status();
        let headers = resp.headers().clone();
        // Track the per-account rate limit from every response
        // (403/429 responses carry the headers too). Response
        // headers only — the token is never in here.
        if let Some((user_id, account)) = rl {
            self.record_rate_limit(user_id, account, &headers);
        }
        let body_bytes = resp
            .bytes()
            .await
            .map_err(|e| GithubError::Transport(format!("github read: {e}")))?;
        if body_bytes.len() > MAX_RAW_RESPONSE_BYTES {
            return Err(GithubError::ResponseExceeded {
                budget: MAX_RAW_RESPONSE_BYTES,
            });
        }
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        // 304 is a successful revalidation, not an error: hand it
        // back to the caller (an empty body) so it can serve the
        // cached payload and refresh the entry.
        if status.as_u16() == 304 {
            return Ok((status, headers, body));
        }
        if status.as_u16() == 401 {
            return Err(GithubError::Unauthorized(
                "GitHub rejected the personal access token (HTTP 401); reconnect the GitHub \
                 integration via /settings/integrations"
                    .into(),
            ));
        }
        if matches!(status.as_u16(), 403 | 429) && rate_limit_remaining_is_zero(&headers) {
            return Err(GithubError::RateLimited {
                hint: rate_limit_hint(&headers),
            });
        }
        if !status.is_success() {
            return Err(GithubError::Upstream {
                status: status.as_u16(),
                body: truncate(&body, ERROR_BODY_CAP),
            });
        }
        Ok((status, headers, body))
    }

    /// `GET /user` returning the profile plus the `X-OAuth-Scopes`
    /// header (the scopes are safe to display per AGENTS.md §6; the
    /// token is not). Used by the account add/update endpoint to
    /// capture `login` + scopes when a token is probed.
    pub async fn get_user(
        &self,
        token: &SecretString,
    ) -> Result<(Value, Option<String>), GithubError> {
        let (v, headers) = self.get_raw(token, "/user", &[]).await?;
        let scopes = headers
            .get("x-oauth-scopes")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Ok((v, scopes))
    }
}

/// Canonical cache key: `(user_id, account, tool, args-as-json)`.
fn cache_key(
    user_id: uuid::Uuid,
    account: &str,
    tool: &str,
    args: &Value,
) -> (uuid::Uuid, String, String, String) {
    let canonical = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    (user_id, account.to_string(), tool.to_string(), canonical)
}

/// SHA-256 hex of the canonical args JSON — the `args_hash` column
/// of the L2 `github_cache` table. The full args stay out of the
/// primary key so it stays narrow; the digest is collision-safe for
/// cache-key purposes.
pub fn args_hash(args: &Value) -> String {
    let canonical = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
    let digest = Sha256::digest(canonical.as_bytes());
    hex_encode(&digest)
}

/// Lowercase hex encode (no `hex` crate dependency).
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Extract the `ETag` response header, if present. Response
/// headers only — never contains the token (AGENTS.md §6).
fn etag_of(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `true` when the response headers say the primary rate limit is
/// exhausted (`X-RateLimit-Remaining: 0`).
fn rate_limit_remaining_is_zero(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == "0")
        .unwrap_or(false)
}

/// Human-readable retry hint built from `Retry-After` /
/// `X-RateLimit-Reset`. Never contains the token (response
/// headers only).
fn rate_limit_hint(headers: &reqwest::header::HeaderMap) -> String {
    if let Some(retry_after) = headers.get("retry-after").and_then(|v| v.to_str().ok()) {
        return format!("GitHub rate limit exhausted; retry after {retry_after}s");
    }
    if let Some(reset) = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        let at = DateTime::from_timestamp(reset, 0)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| reset.to_string());
        return format!("GitHub rate limit exhausted; quota resets at {at}");
    }
    "GitHub rate limit exhausted; wait a few minutes before retrying".to_string()
}

/// Build `base_url + path + ?query` with the path segments and
/// query values percent-encoded. Path slashes are preserved
/// (the contents endpoint takes `src/main.rs` as one path).
pub fn build_url(base_url: &str, path: &str, query: &[(String, String)]) -> String {
    let base = base_url.trim_end_matches('/');
    let encoded_path = path
        .trim_start_matches('/')
        .split('/')
        .map(encode_path_segment)
        .collect::<Vec<_>>()
        .join("/");
    let mut url = format!("{base}/{encoded_path}");
    if !query.is_empty() {
        let qs = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .finish();
        url.push('?');
        url.push_str(&qs);
    }
    url
}

/// Percent-encode one URL path segment (RFC 3986 unreserved
/// chars pass through, everything else becomes `%XX`). Spaces
/// encode as `%20` — NOT `+` (a literal `+` in a path is a plus,
/// not a space, and GitHub would not decode it as one).
fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Char-boundary-safe truncation with a marker appended.
pub fn truncate(s: &str, cap: usize) -> String {
    if s.len() <= cap {
        return s.to_string();
    }
    let mut end = cap;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str("\n…[truncated]");
    out
}

/// Render a header map for a debug / log line with the
/// `Authorization` value replaced by `<redacted>` (AGENTS.md
/// §6 — the `redact_command` rule for HTTP). The request builder
/// itself never formats the header map; this helper exists for
/// the rare diagnostic path and for the redaction test.
pub fn redact_authorization(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let v = if name == reqwest::header::AUTHORIZATION {
                "<redacted>".to_string()
            } else {
                value.to_str().unwrap_or("<binary>").to_string()
            };
            (name.as_str().to_string(), v)
        })
        .collect()
}

/// GitHub owner / repo name rules: 1-100 chars, alphanumeric or
/// `-` / `_` / `.`, no leading or trailing hyphen, no `..`.
fn valid_github_name(s: &str) -> bool {
    if s.is_empty() || s.len() > 100 {
        return false;
    }
    if s.starts_with('-') || s.ends_with('-') || s.contains("..") {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Validate a `"owner/repo"` full name (the shape of the
/// `dashboard_repos` vault entries, of the `?repo=` filter, and
/// of the probe-repo body). Returns the `(owner, repo)` pair
/// when valid. Validated **before any network call** so a
/// malformed value can never smuggle a path traversal into the
/// API path.
pub fn valid_repo_full_name(raw: &str) -> Option<(&str, &str)> {
    let (owner, repo) = raw.split_once('/')?;
    if !valid_github_name(owner) || !valid_github_name(repo) {
        return None;
    }
    Some((owner, repo))
}

/// Validate a single GitHub owner (user login or org) name — the
/// same rules as one half of `owner/repo`. Used by the
/// `owners/:owner/repos` dashboard endpoint before any network
/// call.
pub fn valid_owner_name(s: &str) -> bool {
    valid_github_name(s)
}

fn map_egress_error(e: EgressError) -> GithubError {
    match e {
        EgressError::Scheme(s) => {
            GithubError::InvalidArguments(format!("unsupported scheme `{s}`"))
        }
        EgressError::NoHost => GithubError::InvalidArguments("url has no host".into()),
        EgressError::NotInAllowlist { host } => GithubError::SandboxDenied(format!(
            "host `{host}` is not in the GitHub allowlist (set [agents.github].allowlist)"
        )),
        EgressError::DisallowedAddress { host, addr } => GithubError::SandboxDenied(format!(
            "host `{host}` resolves to a disallowed address ({addr})"
        )),
        EgressError::Dns(msg) => GithubError::Transport(format!("dns resolve: {msg}")),
        EgressError::Upstream { status, body } => GithubError::Upstream { status, body },
        EgressError::ResponseExceeded { budget } => GithubError::ResponseExceeded { budget },
        EgressError::Transport(msg) => GithubError::Transport(format!("transport: {msg}")),
        EgressError::UrlParse(msg) => GithubError::InvalidArguments(format!("url parse: {msg}")),
    }
}

// ---------------------------------------------------------------------------
// Dashboard / probe helpers — pure-API reads used by the nagent-server
// `GET /api/integrations/github/prs…` endpoints and by the setup-only
// `POST /api/integrations/github/probe-repo`. They never go through
// the LLM; they share the client's response cache.
// ---------------------------------------------------------------------------

/// Tool name used for the repo probe cache entries.
const API_PROBE_REPO_TOOL: &str = "api_probe_repo";
/// Tool name used for the dashboard list cache entries (kept
/// distinct from the LLM tool names so the two never collide).
const API_LIST_PRS_TOOL: &str = "api_list_prs";
/// Tool name used for the dashboard detail cache entries.
const API_PR_DETAIL_TOOL: &str = "api_pr_detail";
/// Tool name used for the repo-picker owners cache entries.
const API_OWNERS_TOOL: &str = "api_owners";
/// Tool name used for the repo-picker per-owner repos cache entries.
const API_OWNER_REPOS_TOOL: &str = "api_owner_repos";
/// Tool name used for the raw accessible-repo list cache entries, so
/// the owners list and every per-owner view share one upstream fetch
/// per TTL window.
const API_USER_REPOS_TOOL: &str = "api_user_repos";
/// Tool name used for the per-commit CI status cache entries.
const API_CI_TOOL: &str = "api_ci_status";

/// Tool name used for the per-PR issue-comment list cache entries
/// (the Shortcut-link scan reads the PR's issue comments).
const API_PR_COMMENTS_TOOL: &str = "api_pr_comments";

/// `GET /repos/{owner}/{repo}` projected to the small summary the
/// probe-repo endpoint returns. Cached under
/// `(user_id, "api_probe_repo", args)`. Used to verify that the
/// saved PAT actually has access to a repo before the repo is
/// appended to `dashboard_repos`.
pub async fn get_repo(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
    owner: &str,
    repo: &str,
) -> Result<Value, GithubError> {
    let args = serde_json::json!({ "repo": format!("{owner}/{repo}") });
    if let Some(cached) = client
        .cache_get_tiered(user_id, account, API_PROBE_REPO_TOOL, &args)
        .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let raw = client
        .get_tracked(
            token,
            user_id,
            account,
            &format!("/repos/{owner}/{repo}"),
            &[],
        )
        .await?;
    let out = crate::project::project_repo_summary(&raw);
    let encoded = serde_json::to_string(&out)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_PROBE_REPO_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// Parameters for [`list_prs_for_repo`].
pub struct RepoPrsQuery<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    /// `open` / `closed` / `all`.
    pub state: &'a str,
    pub per_page: usize,
    /// Skip the cache read for this call (fresh value still writes
    /// through).
    pub refresh: bool,
}

/// `GET /repos/{owner}/{repo}/pulls?state=…&per_page=…` projected
/// to dashboard rows (one [`crate::project::project_pr_row`] per
/// PR, with `repo` set to `owner/repo`). Cached under
/// `(user_id, "api_list_prs", args)` — unless `refresh` is set, in
/// which case the cache read is skipped (the fresh result still
/// writes through, so the next plain call sees it).
pub async fn list_prs_for_repo(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
    q: &RepoPrsQuery<'_>,
) -> Result<Vec<Value>, GithubError> {
    let owner = q.owner;
    let repo = q.repo;
    let per_page = q.per_page.clamp(1, client.cfg.max_items.clamp(1, 100));
    let args = serde_json::json!({
        "repo": format!("{owner}/{repo}"),
        "state": q.state,
        "per_page": per_page,
    });
    if !q.refresh
        && let Some(cached) = client
            .cache_get_tiered(user_id, account, API_LIST_PRS_TOOL, &args)
            .await
    {
        tracing::info!(
            user_id = %user_id,
            repo = args["repo"].as_str().unwrap_or(""),
            cache = "hit",
            "api_list_prs served from cache"
        );
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let query = vec![
        ("state".to_string(), q.state.to_string()),
        ("per_page".to_string(), per_page.to_string()),
    ];
    let raw = client
        .get_tracked(
            token,
            user_id,
            account,
            &format!("/repos/{owner}/{repo}/pulls"),
            &query,
        )
        .await?;
    let full_name = format!("{owner}/{repo}");
    let prs: Vec<Value> = raw
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|p| crate::project::project_pr_row(&full_name, p))
                .collect()
        })
        .unwrap_or_default();
    let encoded = serde_json::to_string(&prs)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_LIST_PRS_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// Parameters shared by the per-PR dashboard reads
/// ([`get_pr_detail`], [`list_pr_issue_comments`], [`pr_ci_status`]) —
/// a struct so the call sites stay under clippy's argument cap, like
/// [`RepoPrsQuery`] does for the per-repo list.
pub struct PrQuery<'a> {
    pub client: &'a GithubClient,
    pub token: &'a SecretString,
    pub user_id: uuid::Uuid,
    pub account: &'a str,
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: u64,
    /// Skip the response-cache reads for this call (fresh values
    /// still write through).
    pub refresh: bool,
}

impl PrQuery<'_> {
    fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// `GET /repos/{owner}/{repo}/pulls/{number}` projected to the
/// detail shape (additions / deletions / changed_files / comments
/// included — the dashboard detail pane, unlike the LLM tools,
/// is not body-capped by the caller). Cached under
/// `(user_id, "api_pr_detail", args)`; `refresh` skips the cache
/// read (the fresh value still writes through).
pub async fn get_pr_detail(q: &PrQuery<'_>) -> Result<Value, GithubError> {
    let PrQuery {
        client,
        token,
        user_id,
        account,
        owner,
        repo,
        number,
        refresh,
    } = *q;
    if number == 0 {
        return Err(GithubError::InvalidArguments(
            "PR number must be a positive integer".into(),
        ));
    }
    let args = serde_json::json!({
        "repo": q.full_name(),
        "number": number,
    });
    if !refresh
        && let Some(cached) = client
            .cache_get_tiered(user_id, account, API_PR_DETAIL_TOOL, &args)
            .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let raw = client
        .get_tracked(
            token,
            user_id,
            account,
            &format!("/repos/{owner}/{repo}/pulls/{number}"),
            &[],
        )
        .await?;
    let out = crate::project::project_pr_detail(&q.full_name(), &raw);
    let encoded = serde_json::to_string(&out)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_PR_DETAIL_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// `GET /repos/{owner}/{repo}/issues/{number}/comments?per_page=100`
/// projected with [`crate::project::project_issue_comment`] — the
/// issue-comment thread of one PR (where the Shortcut GitHub app
/// posts its story link). Cached under
/// `(user_id, "api_pr_comments", {repo, number})`; `refresh` skips
/// the cache read (the fresh value still writes through).
pub async fn list_pr_issue_comments(q: &PrQuery<'_>) -> Result<Vec<Value>, GithubError> {
    let PrQuery {
        client,
        token,
        user_id,
        account,
        owner,
        repo,
        number,
        refresh,
    } = *q;
    if number == 0 {
        return Err(GithubError::InvalidArguments(
            "PR number must be a positive integer".into(),
        ));
    }
    let args = serde_json::json!({
        "repo": q.full_name(),
        "number": number,
    });
    if !refresh
        && let Some(cached) = client
            .cache_get_tiered(user_id, account, API_PR_COMMENTS_TOOL, &args)
            .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let raw = client
        .get_tracked(
            token,
            user_id,
            account,
            &format!("/repos/{owner}/{repo}/issues/{number}/comments"),
            &[("per_page".to_string(), "100".to_string())],
        )
        .await?;
    let comments: Vec<Value> = raw
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|c| crate::project::project_issue_comment(c, client.cfg.max_body_bytes))
                .collect()
        })
        .unwrap_or_default();
    let encoded = serde_json::to_string(&comments)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_PR_COMMENTS_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// CI status of one PR by number: reads the (cached) PR detail for
/// the head SHA, then the per-SHA [`ci_status`], and attaches the
/// PR's `/checks` URL. This is the per-row endpoint the dashboard's
/// progressive CI enrichment calls; both halves are cached, so a
/// warm call costs no upstream request.
pub async fn pr_ci_status(q: &PrQuery<'_>) -> Result<Value, GithubError> {
    let PrQuery {
        client,
        token,
        user_id,
        account,
        refresh,
        ..
    } = *q;
    let detail = get_pr_detail(q).await?;
    let sha = detail
        .get("head_sha")
        .and_then(|s| s.as_str())
        .unwrap_or("");
    if sha.is_empty() {
        return Ok(serde_json::json!({ "state": "unknown", "detail": "no head sha" }));
    }
    let mut ci = ci_status(
        client,
        token,
        user_id,
        account,
        &q.full_name(),
        sha,
        refresh,
    )
    .await?;
    if let Some(html) = detail.get("html_url").and_then(|u| u.as_str())
        && let Some(obj) = ci.as_object_mut()
    {
        obj.insert(
            "url".into(),
            serde_json::Value::String(format!("{html}/checks")),
        );
    }
    Ok(ci)
}

/// Query for "every repo the token can read": `visibility=all` is
/// what surfaces **private** repos, and
/// `affiliation=owner,collaborator,organization_member` is what
/// surfaces repos where the user is an outside collaborator or an
/// org member — including private repos of orgs they are NOT a
/// visible member of (`GET /user/orgs` hides private memberships, and
/// `GET /orgs/{org}/repos` hides outside-collaborator repos).
/// `type` must NOT be sent here: GitHub answers 422 when `type` is
/// combined with `visibility` or `affiliation`.
const ACCESSIBLE_REPOS_QUERY: &[(&str, &str)] = &[
    ("visibility", "all"),
    ("affiliation", "owner,collaborator,organization_member"),
    ("sort", "pushed"),
    ("per_page", "100"),
];

/// Page size of the accessible-repo list (`per_page` above).
const REPO_LIST_PER_PAGE: usize = 100;
/// Max pages fetched for the accessible-repo list (10 × 100 = 1000
/// repos): enough for realistic accounts while keeping one refresh
/// within a handful of calls against the PAT hourly quota. A short
/// page (fewer than `per_page` items) ends the walk early.
const MAX_REPO_LIST_PAGES: usize = 50;

/// Fetch every repo the token can read (`pushed` desc), walking
/// `GET /user/repos` pages until a short page or
/// `MAX_REPO_LIST_PAGES`. The merged list is cached under
/// `(user_id, "api_user_repos", {})` so the owners list and all
/// per-owner views share one upstream fetch per TTL window. Used
/// both to derive the picker's owner list and as the single source
/// for `list_owner_repos`.
async fn accessible_repos(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
) -> Result<Vec<Value>, GithubError> {
    let args = serde_json::json!({});
    if let Some(cached) = client
        .cache_get_tiered(user_id, account, API_USER_REPOS_TOOL, &args)
        .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str::<Value>(&cached)
            .map(|v| v.as_array().cloned().unwrap_or_default())
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let mut all: Vec<Value> = Vec::new();
    for page in 1..=MAX_REPO_LIST_PAGES {
        let mut query: Vec<(String, String)> = ACCESSIBLE_REPOS_QUERY
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        query.push(("page".to_string(), page.to_string()));
        let raw = client
            .get_tracked(token, user_id, account, "/user/repos", &query)
            .await?;
        let items = raw.as_array().cloned().unwrap_or_default();
        let count = items.len();
        all.extend(items);
        if count < REPO_LIST_PER_PAGE {
            break;
        }
    }
    let encoded = serde_json::to_string(&all)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(user_id, account, API_USER_REPOS_TOOL, &args, encoded, None)
        .await;
    Ok(all)
}

/// `GET /user` + `GET /user/orgs` + `GET /user/repos?visibility=all…` —
/// the owners whose repos the dashboard repo picker can list: the
/// authenticated user's login first (`via: "self"`), then every org
/// they belong to (`via: "org"`, from `/user/orgs`), **plus every
/// owner of an accessible repo** (`via: "repo"` — the `/user/repos`
/// pass is what catches orgs with a private membership or
/// outside-collaborator private repos, which `/user/orgs` misses).
/// Cached under `(user_id, "api_owners", {})`.
///
/// Every entry comes from an access-scoped API call, so the picker
/// can only ever offer repos the saved PAT can actually read.
pub async fn list_owners(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
) -> Result<Value, GithubError> {
    let args = serde_json::json!({});
    if let Some(cached) = client
        .cache_get_tiered(user_id, account, API_OWNERS_TOOL, &args)
        .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let user = client
        .get_tracked(token, user_id, account, "/user", &[])
        .await?;
    let login = user.get("login").and_then(|v| v.as_str()).unwrap_or("");
    let orgs_raw = client
        .get(
            token,
            "/user/orgs",
            &[("per_page".to_string(), "100".to_string())],
        )
        .await?;
    let mut owners: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if !login.is_empty() && seen.insert(login.to_string()) {
        owners.push(serde_json::json!({"login": login, "via": "self"}));
    }
    for o in orgs_raw.as_array().cloned().unwrap_or_default() {
        if let Some(l) = o.get("login").and_then(|v| v.as_str())
            && seen.insert(l.to_string())
        {
            owners.push(serde_json::json!({
                "login": l,
                "avatar_url": o.get("avatar_url"),
                "via": "org",
            }));
        }
    }
    // Owners that only appear through accessible repos (private org
    // membership, outside collaborator) — the whole point of the
    // `/user/repos` pass.
    for repo in accessible_repos(client, token, user_id, account).await? {
        if let Some(l) = repo
            .get("owner")
            .and_then(|o| o.get("login"))
            .and_then(|v| v.as_str())
            && seen.insert(l.to_string())
        {
            owners.push(serde_json::json!({
                "login": l,
                "avatar_url": repo.get("owner").and_then(|o| o.get("avatar_url")),
                "via": "repo",
            }));
        }
    }
    let out = serde_json::json!({
        "user": login,
        "owners": owners,
    });
    let encoded = serde_json::to_string(&out)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_OWNERS_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// One owner's repos (`pushed` desc, up to 10 pages of 100), projected
/// with [`crate::project::project_repo_summary`].
///
/// The single source is `GET /user/repos?visibility=all&affiliation=owner,collaborator,organization_member`
/// (paginated, see [`accessible_repos`]) filtered by
/// `owner.login == owner`: this covers the user's own
/// repos, org-member repos (private included) AND outside-
/// collaborator private repos of orgs the user is not a visible
/// member of — the cases `/orgs/{owner}/repos` and
/// `affiliation=owner` miss. GitHub enforces visibility on the
/// upstream call, so an owner the PAT cannot see simply yields an
/// empty list. Archived repos are dropped unless
/// `include_archived` is set (picker "show archived" checkbox).
/// Cached under `(user_id, "api_owner_repos", {owner, include_archived})`.
pub async fn list_owner_repos(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
    owner: &str,
    include_archived: bool,
) -> Result<Value, GithubError> {
    if !valid_owner_name(owner) {
        return Err(GithubError::InvalidArguments(format!(
            "invalid owner name `{owner}`"
        )));
    }
    let args = serde_json::json!({ "owner": owner, "include_archived": include_archived });
    if let Some(cached) = client
        .cache_get_tiered(user_id, account, API_OWNER_REPOS_TOOL, &args)
        .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let repos: Vec<Value> = accessible_repos(client, token, user_id, account)
        .await?
        .into_iter()
        .filter(|r| {
            r.get("owner")
                .and_then(|o| o.get("login"))
                .and_then(|v| v.as_str())
                .map(|l| l.eq_ignore_ascii_case(owner))
                .unwrap_or(false)
        })
        // Archived repos are hidden unless explicitly requested.
        .filter(|r| {
            include_archived || !r.get("archived").and_then(|a| a.as_bool()).unwrap_or(false)
        })
        .map(|r| crate::project::project_repo_summary(&r))
        .collect();
    let out = serde_json::json!({
        "owner": owner,
        "count": repos.len(),
        "repos": repos,
    });
    let encoded = serde_json::to_string(&out)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(
            user_id,
            account,
            API_OWNER_REPOS_TOOL,
            &args,
            encoded.clone(),
            None,
        )
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// Collapse a `check-runs` payload into one `(state, detail)` pair:
/// any queued / in-progress run → `pending`; else any completed run
/// with a failing conclusion → `failure`; else any success →
/// `success`; else `none` ("no checks"). The detail is a compact
/// per-conclusion count, e.g. `"3 checks: 2 success, 1 failure"`.
fn aggregate_check_runs(payload: &Value) -> (String, String) {
    let runs = payload
        .get("check_runs")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    if runs.is_empty() {
        return ("none".to_string(), "no check runs".to_string());
    }
    let mut pending = 0usize;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for run in &runs {
        let status = run.get("status").and_then(|s| s.as_str()).unwrap_or("");
        match status {
            "queued" | "in_progress" | "waiting" | "requested" | "pending" => pending += 1,
            "completed" => {
                let conclusion = run
                    .get("conclusion")
                    .and_then(|c| c.as_str())
                    .unwrap_or("neutral");
                *counts.entry(conclusion.to_string()).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    let failing: usize = [
        "failure",
        "cancelled",
        "timed_out",
        "action_required",
        "startup_failure",
    ]
    .iter()
    .map(|k| counts.get(*k).copied().unwrap_or(0))
    .sum();
    let state = if pending > 0 {
        "pending"
    } else if failing > 0 {
        "failure"
    } else if counts.get("success").copied().unwrap_or(0) > 0 {
        "success"
    } else {
        "none"
    };
    let mut parts: Vec<String> = counts.iter().map(|(k, v)| format!("{v} {k}")).collect();
    if pending > 0 {
        parts.push(format!("{pending} pending"));
    }
    let detail = format!("{} checks: {}", runs.len(), parts.join(", "));
    (state.to_string(), detail)
}

/// CI state of one commit SHA: `GET /repos/{o}/{r}/commits/{sha}/check-runs`
/// (GitHub Actions et al.), falling back to the combined
/// `…/commits/{sha}/status` API when the repo reports no check runs
/// (legacy external CI). Returns `{"state": success|failure|pending|none,
/// "detail": "…"}`; the caller adds the `url` (the PR's /checks tab).
/// Cached under `(user_id, "api_ci_status", {repo, sha})` — CI state
/// only changes when the head SHA changes, and the SHA is part of
/// the key. `refresh` skips the cache read (the fresh value still
/// writes through). A 404 (no access to the repo anymore) maps to
/// `{"state": "unknown"}` rather than an error so one dead repo
/// cannot fail the whole dashboard enrichment.
pub async fn ci_status(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
    repo: &str,
    sha: &str,
    refresh: bool,
) -> Result<Value, GithubError> {
    let args = serde_json::json!({ "repo": repo, "sha": sha });
    if !refresh
        && let Some(cached) = client
            .cache_get_tiered(user_id, account, API_CI_TOOL, &args)
            .await
    {
        tracing::debug!(user_id = %user_id, "github api cache hit");
        return serde_json::from_str(&cached)
            .map_err(|e| GithubError::Transport(format!("github cache decode: {e}")));
    }
    let Some((owner, name)) = valid_repo_full_name(repo) else {
        return Err(GithubError::InvalidArguments(format!(
            "invalid owner/repo `{repo}`"
        )));
    };
    let out = match client
        .get(
            token,
            &format!("/repos/{owner}/{name}/commits/{sha}/check-runs"),
            &[("per_page".to_string(), "100".to_string())],
        )
        .await
    {
        Ok(payload) => {
            let (state, detail) = aggregate_check_runs(&payload);
            if state == "none" {
                // No check runs: try the combined status API.
                match client
                    .get(
                        token,
                        &format!("/repos/{owner}/{name}/commits/{sha}/status"),
                        &[],
                    )
                    .await
                {
                    Ok(status_payload) => {
                        let raw = status_payload
                            .get("state")
                            .and_then(|s| s.as_str())
                            .unwrap_or("none");
                        let state = match raw {
                            "success" => "success",
                            "failure" | "error" => "failure",
                            "pending" => "pending",
                            _ => "none",
                        };
                        let total = status_payload.get("total_count").cloned();
                        serde_json::json!({
                            "state": state,
                            "detail": match total {
                                Some(t) => format!("status API: {raw} ({t} statuses)"),
                                None => format!("status API: {raw}"),
                            },
                        })
                    }
                    Err(_) => serde_json::json!({ "state": "none", "detail": "no check runs" }),
                }
            } else {
                serde_json::json!({ "state": state, "detail": detail })
            }
        }
        Err(GithubError::Upstream { status: 404, .. }) => {
            serde_json::json!({ "state": "unknown", "detail": "no access to CI status" })
        }
        Err(e) => return Err(e),
    };
    let encoded = serde_json::to_string(&out)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))?;
    client
        .cache_put_tiered(user_id, account, API_CI_TOOL, &args, encoded.clone(), None)
        .await;
    serde_json::from_str(&encoded)
        .map_err(|e| GithubError::Transport(format!("github encode: {e}")))
}

/// Bounded-concurrency fan-out: run `f` on every item with at most
/// `permits` tasks in flight, and return the outputs in completion
/// order. Used by the dashboard aggregation so N repos (or N CI
/// lookups) do not serialize on the upstream RTT — the bound comes
/// from [`GithubConfig::aggregate_concurrency`].
async fn fan_out_bounded<T, O, F, Fut>(items: Vec<T>, permits: usize, f: F) -> Vec<O>
where
    T: Send + 'static,
    O: Send + 'static,
    F: Fn(T) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = O> + Send,
{
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(permits.max(1)));
    let f = std::sync::Arc::new(f);
    let mut set = tokio::task::JoinSet::new();
    for item in items {
        let sem = sem.clone();
        let f = f.clone();
        set.spawn(async move {
            // A closed semaphore means the fan-out is being torn
            // down; run without a permit rather than losing the item.
            let _permit = sem.acquire_owned().await.ok();
            f(item).await
        });
    }
    let mut out = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(o) = joined {
            out.push(o);
        }
    }
    out
}

/// Pick the winner from parallel per-account probe results: the
/// smallest account index whose probe succeeded (accounts are
/// ordered default-first, so "first in order wins" is preserved even
/// when the probes run concurrently). Returns
/// `(winner, saw_404, first_other)` — the caller maps the fallback
/// cases onto the same errors the sequential probe produced.
fn pick_probe_winner(
    results: &[(usize, Result<(), GithubError>)],
) -> (Option<usize>, bool, Option<usize>) {
    let mut winner: Option<usize> = None;
    let mut saw_404 = false;
    let mut first_other: Option<usize> = None;
    for (idx, res) in results {
        match res {
            Ok(()) => {
                if winner.is_none_or(|w| *idx < w) {
                    winner = Some(*idx);
                }
            }
            Err(GithubError::Upstream { status: 404, .. }) => saw_404 = true,
            Err(_) => {
                if first_other.is_none_or(|w| *idx < w) {
                    first_other = Some(*idx);
                }
            }
        }
    }
    (winner, saw_404, first_other)
}

/// Parameters for [`list_dashboard_prs`].
pub struct DashboardPrsQuery<'a> {
    /// The configured `dashboard_repos` entries.
    pub repos: &'a [String],
    /// Optional `"owner/repo"` filter (already validated by the
    /// caller against `repos`).
    pub filter: Option<&'a str>,
    /// `open` / `closed` / `all`.
    pub state: &'a str,
    /// Row cap after the merge (clamped to `[1, cfg.max_items]`).
    pub limit: usize,
    /// Attach a per-row `ci` object (see [`ci_status`]) — costs up to
    /// one extra cached call per returned row, so opt-in.
    pub enrich: bool,
    /// Skip the response-cache reads for this call (fresh values
    /// still write through) — used by the UI's Refresh button so a
    /// just-merged PR disappears immediately instead of lingering
    /// for up to `cache_ttl_secs`.
    pub refresh: bool,
    /// Keep draft PRs in the merged list. Drafts are dropped by
    /// default: they are work in progress, and the dashboard is
    /// meant to answer "what is ready to review?".
    pub include_drafts: bool,
}

/// Aggregate the open (or `state`-filtered) PRs of every repo in
/// `repos` — the body of `GET /api/integrations/github/prs`.
///
/// - `filter`, when set, restricts the fan-out to that one repo
///   (already validated by the caller against `repos`).
/// - Each repo is queried with `per_page = 100` (first page only);
///   the rows are merged, sorted by `updated_at` descending, and
///   truncated to `limit` (clamped to `[1, cfg.max_items]`).
/// - `enrich` attaches a `ci` object (`state` + `detail` + `url`) to
///   every returned row, fetched per head SHA after the truncation
///   (so at most `limit` extra calls, cached per SHA). A failing CI
///   lookup degrades to `{"state": "unknown"}` on that row only.
/// - A repo answering 404 / 403 (access revoked since it was
///   added) does NOT fail the whole call: it lands in
///   `repo_errors`. Token-level failures (401, rate limit,
///   transport) propagate as `Err` because every repo would fail
///   the same way.
pub async fn list_dashboard_prs(
    client: &GithubClient,
    token: &SecretString,
    user_id: uuid::Uuid,
    account: &str,
    q: &DashboardPrsQuery<'_>,
) -> Result<Value, GithubError> {
    let t0 = std::time::Instant::now();
    let limit = q.limit.clamp(1, client.cfg.max_items.max(1));
    let selected: Vec<&String> = match q.filter {
        Some(f) => q.repos.iter().filter(|r| r.as_str() == f).collect(),
        None => q.repos.iter().collect(),
    };
    let repos_count = selected.len();
    let mut repo_errors: Vec<Value> = Vec::new();
    // Fan out over the selected repos with at most
    // `aggregate_concurrency` concurrent upstream calls — the former
    // sequential loop made the first load / Refresh take
    // N × upstream-RTT.
    let items: Vec<(String, String, String)> = selected
        .iter()
        .filter_map(|repo| {
            let Some((owner, name)) = valid_repo_full_name(repo) else {
                repo_errors.push(serde_json::json!({
                    "repo": repo,
                    "error": "invalid owner/repo entry in the saved dashboard list",
                }));
                return None;
            };
            Some((repo.to_string(), owner.to_string(), name.to_string()))
        })
        .collect();
    let client_c = client.clone();
    let token_c = token.clone();
    let account_s = account.to_string();
    let state_s = q.state.to_string();
    let refresh = q.refresh;
    let results = fan_out_bounded(
        items,
        client.cfg.aggregate_concurrency,
        move |(full, owner, name)| {
            let client = client_c.clone();
            let token = token_c.clone();
            let account = account_s.clone();
            let state = state_s.clone();
            async move {
                let repo_q = RepoPrsQuery {
                    owner: &owner,
                    repo: &name,
                    state: &state,
                    per_page: 100,
                    refresh,
                };
                let res = list_prs_for_repo(&client, &token, user_id, &account, &repo_q).await;
                (full, res)
            }
        },
    )
    .await;
    let mut prs: Vec<Value> = Vec::new();
    for (repo, res) in results {
        match res {
            Ok(mut rows) => {
                for row in &mut rows {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert(
                            "account".into(),
                            serde_json::Value::String(account.to_string()),
                        );
                    }
                }
                prs.extend(rows);
            }
            Err(e @ GithubError::Unauthorized(_))
            | Err(e @ GithubError::RateLimited { .. })
            | Err(e @ GithubError::Transport(_))
            | Err(e @ GithubError::SandboxDenied(_))
            | Err(e @ GithubError::ResponseExceeded { .. }) => return Err(e),
            Err(GithubError::Upstream { status, body }) => {
                let msg = if status == 404 || status == 403 {
                    "no access to this repo with the saved token (or it does not exist)".to_string()
                } else {
                    format!("HTTP {status}: {body}")
                };
                repo_errors.push(serde_json::json!({ "repo": repo, "account": account, "status": status, "error": msg }));
            }
            Err(GithubError::InvalidArguments(msg)) => {
                repo_errors
                    .push(serde_json::json!({ "repo": repo, "account": account, "error": msg }));
            }
        }
    }
    // Defense in depth for `state=open`: upstream never returns
    // merged PRs for it, but a cached page can predate a merge —
    // drop rows flagged merged so the open list stays honest.
    if q.state == "open" {
        prs.retain(|p| !p.get("merged").and_then(|m| m.as_bool()).unwrap_or(false));
    }
    if !q.include_drafts {
        prs.retain(|p| !p.get("draft").and_then(|d| d.as_bool()).unwrap_or(false));
    }
    // ISO 8601 timestamps sort lexicographically; missing values
    // sink to the bottom.
    prs.sort_by(|a, b| {
        let ka = a.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
        let kb = b.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
        kb.cmp(ka)
    });
    let total = prs.len();
    prs.truncate(limit);
    if q.enrich {
        // Same bounded fan-out for the per-SHA CI lookups (up to
        // `limit` extra calls otherwise serialized).
        let items: Vec<(usize, String, String, String)> = prs
            .iter()
            .enumerate()
            .map(|(i, pr)| {
                (
                    i,
                    pr.get("repo")
                        .and_then(|r| r.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pr.get("head_sha")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pr.get("html_url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect();
        let client_c = client.clone();
        let token_c = token.clone();
        let account_s = account.to_string();
        let ci_results = fan_out_bounded(
            items,
            client.cfg.aggregate_concurrency,
            move |(i, repo, sha, html)| {
                let client = client_c.clone();
                let token = token_c.clone();
                let account = account_s.clone();
                async move {
                    let mut ci =
                        match ci_status(&client, &token, user_id, &account, &repo, &sha, refresh)
                            .await
                        {
                            Ok(v) => v,
                            Err(_) => {
                                serde_json::json!({ "state": "unknown", "detail": "unavailable" })
                            }
                        };
                    if !html.is_empty()
                        && let Some(obj) = ci.as_object_mut()
                    {
                        obj.insert(
                            "url".into(),
                            serde_json::Value::String(format!("{html}/checks")),
                        );
                    }
                    (i, ci)
                }
            },
        )
        .await;
        for (i, ci) in ci_results {
            if let Some(obj) = prs[i].as_object_mut() {
                obj.insert("ci".into(), ci);
            }
        }
    }
    tracing::info!(
        user_id = %user_id,
        call = "list_dashboard_prs",
        account,
        repos = repos_count,
        rows = prs.len(),
        repo_errors = repo_errors.len(),
        enrich = q.enrich,
        refresh = q.refresh,
        elapsed_ms = t0.elapsed().as_millis() as u64,
        "github dashboard prs aggregated"
    );
    Ok(serde_json::json!({
        "repos": q.repos,
        "filter": q.filter,
        "state": q.state,
        "total": total,
        "count": prs.len(),
        "prs": prs,
        "repo_errors": repo_errors,
    }))
}

// ---------------------------------------------------------------------------
// Multi-account fan-out (plan 1795793328177): named accounts, repo →
// account resolution, and the cross-account dashboard aggregation.
// ---------------------------------------------------------------------------

/// One resolved `(name, token)` pair for the fan-out helpers.
pub struct AccountToken<'a> {
    pub name: &'a str,
    pub token: &'a SecretString,
}

/// Resolve which account can read `"owner/repo"` (plan
/// 1795793328177 §2.3):
///
/// 1. the client's in-memory `(user_id, repo) → account` map (fed by
///    the probe-repo endpoint and by previous successful calls);
/// 2. `persisted` — the `github.repo_accounts` vault map
///    (`"owner/repo" → account`), seeded into the in-memory map;
/// 3. otherwise probe every account **in parallel** (bounded by
///    `aggregate_concurrency`), first account in list order (default
///    first) that can read the repo wins; the result (positive AND
///    negative) is cached in memory for `cache_ttl_secs` because 404s
///    count against the rate limit.
///
/// On total miss returns `GithubError::Upstream { status: 404 }`
/// whose body lists the account **names** tried — never tokens.
pub async fn resolve_repo_account(
    client: &GithubClient,
    accounts: &[AccountToken<'_>],
    user_id: uuid::Uuid,
    repo: &str,
    persisted: Option<&std::collections::HashMap<String, String>>,
) -> Result<(String, SecretString), GithubError> {
    if let Some(hit) = client.repo_account_get(user_id, repo) {
        return match hit {
            Some(name) => find_account(accounts, &name).map_err(|_| {
                GithubError::InvalidArguments(format!(
                    "repo `{repo}` is mapped to account `{name}` which no longer exists"
                ))
            }),
            None => Err(GithubError::Upstream {
                status: 404,
                body: format!(
                    "no configured account can read `{repo}` (tried: {})",
                    accounts
                        .iter()
                        .map(|a| a.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        };
    }
    if let Some(map) = persisted
        && let Some(name) = map.get(repo)
    {
        client.repo_account_put(user_id, repo, Some(name.clone()));
        return find_account(accounts, name).map_err(|_| {
            GithubError::InvalidArguments(format!(
                "repo `{repo}` is mapped to account `{name}` which no longer exists"
            ))
        });
    }
    let Some((owner, name)) = valid_repo_full_name(repo) else {
        return Err(GithubError::InvalidArguments(format!(
            "invalid owner/repo `{repo}`"
        )));
    };
    // Probe every account **in parallel** (bounded by
    // `aggregate_concurrency`) instead of in order: on a cold
    // repo→account cache the sequential loop cost one upstream RTT
    // per account. 404 means "cannot read"; 401/403 (revoked /
    // forbidden token) also count as "cannot read" for that account
    // so one dead token does not hide a repo another account can
    // see. The first account **in list order** (default first) that
    // can read the repo wins — see [`pick_probe_winner`].
    let probe_items: Vec<usize> = (0..accounts.len()).collect();
    let client_c = client.clone();
    let path = format!("/repos/{owner}/{name}");
    let accounts_owned: Vec<(String, SecretString)> = accounts
        .iter()
        .map(|a| (a.name.to_string(), a.token.clone()))
        .collect();
    let probe_results = fan_out_bounded(probe_items, client.cfg.aggregate_concurrency, move |i| {
        let client = client_c.clone();
        let path = path.clone();
        let (name, token) = accounts_owned[i].clone();
        async move {
            let res = client.get_tracked(&token, user_id, &name, &path, &[]).await;
            (i, res.map(|_| ()))
        }
    })
    .await;
    let (winner, saw_404, first_other) = pick_probe_winner(&probe_results);
    if let Some(i) = winner {
        let acc = &accounts[i];
        client.repo_account_put(user_id, repo, Some(acc.name.to_string()));
        return Ok((acc.name.to_string(), acc.token.clone()));
    }
    // Negative result is cached too (404s burn quota).
    client.repo_account_put(user_id, repo, None);
    // When at least one account answered 404 the repo is genuinely
    // invisible → the 404 listing the account names wins; when no
    // account 404'd (e.g. every token revoked) the credential error
    // is the useful signal.
    if !saw_404
        && let Some(i) = first_other
        && let Some((_, Err(e))) = probe_results.into_iter().find(|(idx, _)| *idx == i)
    {
        return Err(e);
    }
    Err(GithubError::Upstream {
        status: 404,
        body: format!(
            "no configured account can read `{repo}` (tried: {})",
            accounts
                .iter()
                .map(|a| a.name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    })
}

/// Find an account by name in the fan-out slice.
fn find_account(
    accounts: &[AccountToken<'_>],
    name: &str,
) -> Result<(String, SecretString), GithubError> {
    accounts
        .iter()
        .find(|a| a.name == name)
        .map(|a| (a.name.to_string(), a.token.clone()))
        .ok_or_else(|| {
            GithubError::InvalidArguments(format!(
                "unknown GitHub account `{name}` (configured: {})",
                accounts
                    .iter()
                    .map(|a| a.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// Parameters for [`list_dashboard_prs_multi`] — same as
/// [`DashboardPrsQuery`] plus the persisted repo → account map.
pub struct MultiDashboardPrsQuery<'a> {
    /// The configured `dashboard_repos` entries.
    pub repos: &'a [String],
    /// Optional `"owner/repo"` filter (already validated by the
    /// caller against `repos`).
    pub filter: Option<&'a str>,
    /// `open` / `closed` / `all`.
    pub state: &'a str,
    /// Row cap after the merge (clamped to `[1, cfg.max_items]`).
    pub limit: usize,
    /// Attach a per-row `ci` object — costs up to one extra cached
    /// call per returned row, so opt-in.
    pub enrich: bool,
    /// Skip the response-cache reads for this call.
    pub refresh: bool,
    /// Keep draft PRs in the merged list — see
    /// [`DashboardPrsQuery::include_drafts`].
    pub include_drafts: bool,
    /// The persisted `github.repo_accounts` map
    /// (`"owner/repo" → account name`), when present.
    pub repo_accounts: Option<&'a std::collections::HashMap<String, String>>,
}

/// Cross-account aggregation of the dashboard PR list (plan
/// 1795793328177 §3): every configured repo is resolved to the
/// account that can read it (via the persisted `repo_accounts` map,
/// else live resolution — see [`resolve_repo_account`]), fetched
/// with that account's token, and the rows are tagged
/// `"account": "<name>"`, merged by `updated_at` desc and truncated
/// to `limit`. Per-repo failures land in `repo_errors` (each entry
/// carries the `account` that failed); token-level failures of the
/// *resolving* account propagate. A repo visible through two
/// accounts appears once (deduped by `repo` + `number`, first
/// account in the list wins).
pub async fn list_dashboard_prs_multi(
    client: &GithubClient,
    accounts: &[AccountToken<'_>],
    user_id: uuid::Uuid,
    q: &MultiDashboardPrsQuery<'_>,
) -> Result<Value, GithubError> {
    let t0 = std::time::Instant::now();
    let limit = q.limit.clamp(1, client.cfg.max_items.max(1));
    let selected: Vec<&String> = match q.filter {
        Some(f) => q.repos.iter().filter(|r| r.as_str() == f).collect(),
        None => q.repos.iter().collect(),
    };
    let repos_count = selected.len();
    let mut repo_errors: Vec<Value> = Vec::new();
    // Fan out over the selected repos with at most
    // `aggregate_concurrency` concurrent tasks — each task resolves
    // the repo→account mapping (itself parallel-probed on a cold
    // cache, see [`resolve_repo_account`]) and then fetches the PRs
    // with that account's token. The former sequential loop made the
    // first load / Refresh take N × upstream-RTT.
    let accounts_owned: std::sync::Arc<Vec<(String, SecretString)>> = std::sync::Arc::new(
        accounts
            .iter()
            .map(|a| (a.name.to_string(), a.token.clone()))
            .collect(),
    );
    let persisted_owned = q.repo_accounts.cloned();
    let items: Vec<String> = selected
        .iter()
        .filter_map(|repo| {
            if valid_repo_full_name(repo).is_none() {
                repo_errors.push(serde_json::json!({
                    "repo": repo,
                    "error": "invalid owner/repo entry in the saved dashboard list",
                }));
                return None;
            }
            Some(repo.to_string())
        })
        .collect();
    let client_c = client.clone();
    let state_s = q.state.to_string();
    let refresh = q.refresh;
    let accounts_for_ci = accounts_owned.clone();
    let results =
        fan_out_bounded(items, client.cfg.aggregate_concurrency, move |full| {
            let client = client_c.clone();
            let accounts = accounts_owned.clone();
            let persisted = persisted_owned.clone();
            let state = state_s.clone();
            async move {
                let refs: Vec<AccountToken<'_>> = accounts
                    .iter()
                    .map(|(n, t)| AccountToken { name: n, token: t })
                    .collect();
                // Resolve the account that can read this repo, then
                // fetch the PRs with that account's token.
                let (account, token) =
                    match resolve_repo_account(&client, &refs, user_id, &full, persisted.as_ref())
                        .await
                    {
                        Ok(pair) => pair,
                        Err(e) => return (full, None, Err(e)),
                    };
                let Some((owner, name)) = valid_repo_full_name(&full) else {
                    let err = GithubError::InvalidArguments(format!("invalid owner/repo `{full}`"));
                    return (full, Some(account), Err(err));
                };
                let repo_q = RepoPrsQuery {
                    owner,
                    repo: name,
                    state: &state,
                    per_page: 100,
                    refresh,
                };
                let res = list_prs_for_repo(&client, &token, user_id, &account, &repo_q).await;
                (full, Some(account), res)
            }
        })
        .await;
    let mut prs: Vec<Value> = Vec::new();
    for (repo, resolved, res) in results {
        let Some(account) = resolved else {
            // resolve_repo_account failed for this repo.
            match res {
                Err(GithubError::Upstream { status: 404, body }) => {
                    repo_errors.push(serde_json::json!({
                        "repo": repo,
                        "status": 404,
                        "error": body,
                    }));
                }
                Err(e) => return Err(e),
                Ok(_) => {}
            }
            continue;
        };
        match res {
            Ok(mut rows) => {
                for row in &mut rows {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("account".into(), serde_json::Value::String(account.clone()));
                    }
                }
                prs.extend(rows);
            }
            Err(e @ GithubError::Unauthorized(_))
            | Err(e @ GithubError::RateLimited { .. })
            | Err(e @ GithubError::Transport(_))
            | Err(e @ GithubError::SandboxDenied(_))
            | Err(e @ GithubError::ResponseExceeded { .. }) => return Err(e),
            Err(GithubError::Upstream { status, body }) => {
                let msg = if status == 404 || status == 403 {
                    "no access to this repo with this account's token (or it does not exist)"
                        .to_string()
                } else {
                    format!("HTTP {status}: {body}")
                };
                repo_errors.push(serde_json::json!({
                    "repo": repo,
                    "account": account,
                    "status": status,
                    "error": msg,
                }));
            }
            Err(GithubError::InvalidArguments(msg)) => {
                repo_errors
                    .push(serde_json::json!({ "repo": repo, "account": account, "error": msg }));
            }
        }
    }
    if q.state == "open" {
        prs.retain(|p| !p.get("merged").and_then(|m| m.as_bool()).unwrap_or(false));
    }
    if !q.include_drafts {
        prs.retain(|p| !p.get("draft").and_then(|d| d.as_bool()).unwrap_or(false));
    }
    // Dedupe by (repo, number): the same repo reachable through two
    // accounts appears once — first account in the list wins.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    prs.retain(|p| {
        let key = format!(
            "{}:{}",
            p.get("repo").and_then(|r| r.as_str()).unwrap_or(""),
            p.get("number").map(|n| n.to_string()).unwrap_or_default()
        );
        seen.insert(key)
    });
    prs.sort_by(|a, b| {
        let ka = a.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
        let kb = b.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
        kb.cmp(ka)
    });
    let total = prs.len();
    prs.truncate(limit);
    if q.enrich {
        // Same bounded fan-out for the per-SHA CI lookups.
        let items: Vec<(usize, String, String, String, String)> = prs
            .iter()
            .enumerate()
            .map(|(i, pr)| {
                (
                    i,
                    pr.get("repo")
                        .and_then(|r| r.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pr.get("head_sha")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pr.get("html_url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string(),
                    pr.get("account")
                        .and_then(|a| a.as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect();
        let client_c = client.clone();
        let ci_results = fan_out_bounded(
            items,
            client.cfg.aggregate_concurrency,
            move |(i, repo, sha, html, account)| {
                let client = client_c.clone();
                let accounts = accounts_for_ci.clone();
                async move {
                    let refs: Vec<AccountToken<'_>> = accounts
                        .iter()
                        .map(|(n, t)| AccountToken { name: n, token: t })
                        .collect();
                    let token = match find_account(&refs, &account) {
                        Ok((_, t)) => t,
                        Err(_) => {
                            return (
                                i,
                                serde_json::json!({"state": "unknown", "detail": "account gone"}),
                            );
                        }
                    };
                    let mut ci =
                        match ci_status(&client, &token, user_id, &account, &repo, &sha, refresh)
                            .await
                        {
                            Ok(v) => v,
                            Err(_) => {
                                serde_json::json!({ "state": "unknown", "detail": "unavailable" })
                            }
                        };
                    if !html.is_empty()
                        && let Some(obj) = ci.as_object_mut()
                    {
                        obj.insert(
                            "url".into(),
                            serde_json::Value::String(format!("{html}/checks")),
                        );
                    }
                    (i, ci)
                }
            },
        )
        .await;
        for (i, ci) in ci_results {
            if let Some(obj) = prs[i].as_object_mut() {
                obj.insert("ci".into(), ci);
            }
        }
    }
    tracing::info!(
        user_id = %user_id,
        call = "list_dashboard_prs_multi",
        accounts = accounts.len(),
        repos = repos_count,
        rows = prs.len(),
        repo_errors = repo_errors.len(),
        enrich = q.enrich,
        refresh = q.refresh,
        elapsed_ms = t0.elapsed().as_millis() as u64,
        "github dashboard prs aggregated (multi-account)"
    );
    Ok(serde_json::json!({
        "repos": q.repos,
        "filter": q.filter,
        "state": q.state,
        "total": total,
        "count": prs.len(),
        "prs": prs,
        "repo_errors": repo_errors,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_probe_winner_prefers_the_earliest_successful_account() {
        // Account 0 404s, accounts 1 and 2 succeed → the smallest
        // successful index (1) wins; account 3's credential error is
        // only a fallback.
        let results = vec![
            (
                0,
                Err(GithubError::Upstream {
                    status: 404,
                    body: "nf".into(),
                }),
            ),
            (1, Ok(())),
            (2, Ok(())),
            (3, Err(GithubError::Unauthorized("revoked".into()))),
        ];
        let (winner, saw_404, first_other) = pick_probe_winner(&results);
        assert_eq!(winner, Some(1));
        assert!(saw_404);
        assert_eq!(first_other, Some(3));
    }

    #[test]
    fn pick_probe_winner_fallbacks_when_nothing_succeeds() {
        let results = vec![
            (
                0,
                Err(GithubError::Upstream {
                    status: 404,
                    body: "nf".into(),
                }),
            ),
            (1, Err(GithubError::Unauthorized("revoked".into()))),
        ];
        let (winner, saw_404, first_other) = pick_probe_winner(&results);
        assert_eq!(winner, None);
        assert!(saw_404);
        assert_eq!(first_other, Some(1));
        // No 404 at all → the caller surfaces the credential error.
        let results2 = vec![(
            0,
            Err(GithubError::RateLimited {
                hint: "reset".into(),
            }),
        )];
        let (winner, saw_404, first_other) = pick_probe_winner(&results2);
        assert_eq!(winner, None);
        assert!(!saw_404);
        assert_eq!(first_other, Some(0));
    }

    #[test]
    fn build_url_encodes_query_but_keeps_path_slashes() {
        let url = build_url(
            "https://api.github.com/",
            "/repos/octo/hello world/contents/src/main.rs",
            &[("q".to_string(), "author:@me is:open repo:a/b".to_string())],
        );
        assert!(
            url.starts_with("https://api.github.com/repos/octo/hello%20world/contents/src/main.rs")
        );
        assert!(url.contains("q=author%3A%40me+is%3Aopen+repo%3Aa%2Fb"));
    }

    #[test]
    fn build_url_without_query_has_no_question_mark() {
        let url = build_url("https://api.github.com", "/user", &[]);
        assert_eq!(url, "https://api.github.com/user");
    }

    #[test]
    fn truncate_is_char_boundary_safe() {
        let s = "aé€b".repeat(100);
        let t = truncate(&s, 10);
        assert!(t.ends_with("…[truncated]"));
        assert!(t.len() <= 10 + "\n…[truncated]".len());
    }

    #[test]
    fn aggregate_check_runs_maps_to_pending_failure_success_none() {
        let runs = |list: serde_json::Value| serde_json::json!({ "total_count": list.as_array().unwrap().len(), "check_runs": list });
        let run = |status: &str, conclusion: Option<&str>| {
            let mut r = serde_json::json!({ "status": status });
            if let Some(c) = conclusion {
                r["conclusion"] = serde_json::Value::String(c.to_string());
            }
            r
        };
        assert_eq!(aggregate_check_runs(&runs(serde_json::json!([]))).0, "none");
        assert_eq!(
            aggregate_check_runs(&runs(serde_json::json!([run("in_progress", None)]))).0,
            "pending"
        );
        assert_eq!(
            aggregate_check_runs(&runs(serde_json::json!([
                run("completed", Some("success")),
                run("completed", Some("failure")),
            ])))
            .0,
            "failure"
        );
        let (state, detail) = aggregate_check_runs(&runs(serde_json::json!([
            run("completed", Some("success")),
            run("completed", Some("success")),
            run("completed", Some("neutral")),
        ])));
        assert_eq!(state, "success");
        // counts are sorted by conclusion name (BTreeMap)
        assert!(
            detail.contains("3 checks: 1 neutral, 2 success"),
            "{detail}"
        );
        // A pending run wins even when a failure is also present.
        assert_eq!(
            aggregate_check_runs(&runs(serde_json::json!([
                run("completed", Some("failure")),
                run("queued", None),
            ])))
            .0,
            "pending"
        );
    }

    #[test]
    fn redact_authorization_masks_the_bearer_token() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            reqwest::header::HeaderValue::from_static("Bearer ghp_secrettoken123"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/vnd.github+json"),
        );
        let rendered = redact_authorization(&headers);
        let auth = rendered
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.clone())
            .expect("authorization header present");
        assert_eq!(auth, "<redacted>");
        let joined = format!("{rendered:?}");
        assert!(!joined.contains("ghp_secrettoken123"));
    }

    #[test]
    fn rate_limit_hint_prefers_retry_after() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "retry-after",
            reqwest::header::HeaderValue::from_static("30"),
        );
        headers.insert(
            "x-ratelimit-remaining",
            reqwest::header::HeaderValue::from_static("0"),
        );
        assert!(rate_limit_remaining_is_zero(&headers));
        assert!(rate_limit_hint(&headers).contains("30s"));
    }

    #[test]
    fn rate_limit_detection_requires_remaining_zero() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "x-ratelimit-remaining",
            reqwest::header::HeaderValue::from_static("4999"),
        );
        assert!(!rate_limit_remaining_is_zero(&headers));
    }

    #[test]
    fn valid_repo_full_name_accepts_canonical_shapes() {
        assert_eq!(
            valid_repo_full_name("octo/hello-world"),
            Some(("octo", "hello-world"))
        );
        assert_eq!(
            valid_repo_full_name("Org_123/repo.name_v2"),
            Some(("Org_123", "repo.name_v2"))
        );
    }

    #[test]
    fn valid_repo_full_name_rejects_malformed_values() {
        for bad in [
            "noslash",
            "a/b/c",
            "../etc",
            "-bad/repo",
            "owner/",
            "",
            "/repo",
            "owner/repo extra",
            "owner/..",
        ] {
            assert!(
                valid_repo_full_name(bad).is_none(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn valid_owner_name_accepts_logins_and_orgs() {
        assert!(valid_owner_name("octo"));
        assert!(valid_owner_name("Org_123"));
        for bad in ["", "-bad", "a/b", "x..y", "with space"] {
            assert!(!valid_owner_name(bad), "expected `{bad}` rejected");
        }
    }

    #[tokio::test]
    async fn cache_roundtrip_respects_ttl() {
        let client = GithubClient::new(GithubConfig::default(), reqwest::Client::new());
        let user = uuid::Uuid::new_v4();
        let args = serde_json::json!({"limit": 10});
        assert!(client.cache_get(user, "default", "tool", &args).is_none());
        client.cache_put(user, "default", "tool", &args, "payload".to_string());
        assert_eq!(
            client.cache_get(user, "default", "tool", &args).as_deref(),
            Some("payload")
        );
        // The account is part of the cache key: the same tool+args
        // under another account misses.
        assert!(client.cache_get(user, "client-a", "tool", &args).is_none());
        // A zero TTL disables the cache entirely.
        let cfg = GithubConfig {
            cache_ttl_secs: 0,
            ..GithubConfig::default()
        };
        let client = GithubClient::new(cfg, reqwest::Client::new());
        client.cache_put(user, "default", "tool", &args, "payload".to_string());
        assert!(client.cache_get(user, "default", "tool", &args).is_none());
    }

    #[test]
    fn repo_account_cache_roundtrip_positive_and_negative() {
        let client = GithubClient::new(GithubConfig::default(), reqwest::Client::new());
        let user = uuid::Uuid::new_v4();
        assert!(client.repo_account_get(user, "octo/hello").is_none());
        client.repo_account_put(user, "octo/hello", Some("client-a".to_string()));
        assert_eq!(
            client.repo_account_get(user, "octo/hello"),
            Some(Some("client-a".to_string()))
        );
        // A negative (all accounts 404) is cached too.
        client.repo_account_put(user, "octo/gone", None);
        assert_eq!(client.repo_account_get(user, "octo/gone"), Some(None));
        // Another user / repo misses.
        assert!(
            client
                .repo_account_get(uuid::Uuid::new_v4(), "octo/hello")
                .is_none()
        );
    }
}
