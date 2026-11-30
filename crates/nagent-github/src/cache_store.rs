//! Persistent L2 cache for the GitHub client (plan 1795894436141
//! residual §1).
//!
//! The wire client keeps a short-lived **L1** in-process map (TTL
//! `cache_ttl_secs`). This module defines the **L2** tier: a
//! [`GithubCacheStore`] trait the `nagent-github` crate consumes
//! without knowing about SQL, and a process-wide slot
//! ([`set_global_cache_store`]) the server fills at boot with its
//! `nagent-db`-backed impl — the same crate-boundary pattern as
//! `DocumentSource` / `MemorySource` (`nagent-agents` stays pure,
//! no `sqlx` here).
//!
//! Rows store response **projections** (already LLM-shaped), never
//! raw upstream bodies and never credentials, so no secret can
//! leak into the table (AGENTS.md §6). The `etag` column keeps the
//! upstream `ETag` so a restarted process can revalidate with
//! `If-None-Match` — a `304` refreshes the entry for free (GitHub
//! does not bill 304s against the rate limit).
//!
//! All store methods are **fail-open**: a store error is logged by
//! the impl and surfaces as a cache miss, never as an API failure.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// One cached entry as the store sees it. `payload` is the projected
/// response JSON; `etag` the upstream `ETag` when the response
/// carried one.
#[derive(Debug, Clone)]
pub struct CacheStoreRow {
    pub payload: String,
    pub etag: Option<String>,
    pub fetched_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// The L2 primary key: `(user_id, account, tool, args_hash)`.
#[derive(Debug, Clone, Copy)]
pub struct CacheStoreKey<'a> {
    pub user_id: Uuid,
    pub account: &'a str,
    pub tool: &'a str,
    pub args_hash: &'a str,
}

/// Persistent cache backend. Implemented by `nagent-server` over
/// the `github_cache` table (`nagent_db::github_cache`); the wire
/// crate only sees this trait.
#[async_trait]
pub trait GithubCacheStore: Send + Sync {
    /// Fetch the row for `key`. `None` on miss AND on store failure
    /// (fail-open — the impl logs the error; the caller falls back
    /// to a live API call).
    async fn get(&self, key: &CacheStoreKey<'_>) -> Option<CacheStoreRow>;

    /// Upsert the row. Failures are logged by the impl and
    /// swallowed (the L1 map still holds the hot entry).
    async fn put(
        &self,
        key: &CacheStoreKey<'_>,
        payload: &str,
        etag: Option<&str>,
        fetched_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    );

    /// Refresh `fetched_at` / `expires_at` after a `304 Not
    /// Modified` revalidation. Failures are logged and swallowed.
    async fn touch(
        &self,
        key: &CacheStoreKey<'_>,
        fetched_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    );

    /// Delete every row expiring before `before`. Used by the
    /// server's periodic sweeper. Default impl is a no-op so a
    /// minimal store does not have to implement it.
    async fn delete_expired(&self, _before: DateTime<Utc>) {}
}

/// Process-wide L2 store slot. The server installs its impl once at
/// boot; every `GithubClient` (chat-tool clients built by the
/// descriptor table AND the dashboard client) consults the slot
/// when it has no store of its own. A `RwLock` (not a `OnceLock`) so
/// test harnesses that boot several apps in one process can
/// re-install without panicking — last write wins.
static GLOBAL_CACHE_STORE: RwLock<Option<Arc<dyn GithubCacheStore>>> = RwLock::new(None);

/// Install the process-wide L2 store. Called once by the server
/// boot path; repeated calls (tests) replace the previous store.
pub fn set_global_cache_store(store: Arc<dyn GithubCacheStore>) {
    match GLOBAL_CACHE_STORE.write() {
        Ok(mut g) => *g = Some(store),
        Err(e) => {
            tracing::error!("github cache store slot poisoned: {e}; keeping the previous store");
        }
    }
}

/// Read the process-wide L2 store, if one was installed.
pub fn global_cache_store() -> Option<Arc<dyn GithubCacheStore>> {
    GLOBAL_CACHE_STORE.read().ok().and_then(|g| g.clone())
}
