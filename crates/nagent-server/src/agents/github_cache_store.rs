//! Server-side [`GithubCacheStore`] impl over the `github_cache`
//! table (plan 1795894436141 residual §1).
//!
//! This is the same crate-boundary pattern as
//! [`StoreDocumentSource`]: the `nagent-github` wire crate only
//! sees the [`GithubCacheStore`] trait, and this adapter gives it
//! the `nagent-db` repository. The stored payloads are response
//! projections (already LLM-shaped), so no credential can land in
//! the table (AGENTS.md §6).
//!
//! All methods are fail-open: a DB error is logged at `warn` and
//! surfaces as a cache miss / a swallowed write, so a broken L2 can
//! never take the GitHub API path down with it.

#[cfg_attr(not(feature = "github-agent"), allow(unused_imports))]
use std::sync::Arc;

use chrono::{DateTime, Utc};

/// Adapter installed process-wide via
/// `nagent_github::set_global_cache_store` at boot (see
/// `app::build_app`). Every `GithubClient` — the chat-tool clients
/// built by the descriptor table AND the dashboard client in
/// `credentials::github_api` — picks it up through the global slot.
#[derive(Debug, Clone)]
pub struct DbGithubCacheStore {
    db: nagent_db::Db,
}

impl DbGithubCacheStore {
    pub fn new(db: nagent_db::Db) -> Self {
        Self { db }
    }

    /// Run the periodic sweep that deletes expired rows. Spawned as
    /// a background task by `app::build_app` (every 10 min).
    pub async fn sweep_expired(&self) {
        match self
            .db
            .admin()
            .github_cache
            .delete_expired(Utc::now())
            .await
        {
            Ok(0) => {}
            Ok(n) => tracing::info!(removed = n, "github L2 cache: expired rows swept"),
            Err(e) => tracing::warn!(error = %e, "github L2 cache: sweep failed"),
        }
    }
}

#[async_trait::async_trait]
impl nagent_github::GithubCacheStore for DbGithubCacheStore {
    async fn get(
        &self,
        key: &nagent_github::CacheStoreKey<'_>,
    ) -> Option<nagent_github::CacheStoreRow> {
        match self
            .db
            .admin()
            .github_cache
            .get(key.user_id, key.account, key.tool, key.args_hash)
            .await
        {
            Ok(Some(row)) => Some(nagent_github::CacheStoreRow {
                payload: row.payload,
                etag: row.etag,
                fetched_at: row.fetched_at,
                expires_at: row.expires_at,
            }),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!(error = %e, "github L2 cache get failed; treating as miss");
                None
            }
        }
    }

    async fn put(
        &self,
        key: &nagent_github::CacheStoreKey<'_>,
        payload: &str,
        etag: Option<&str>,
        fetched_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) {
        let entry = nagent_db::NewGithubCacheEntry {
            user_id: key.user_id,
            account: key.account.to_string(),
            tool: key.tool.to_string(),
            args_hash: key.args_hash.to_string(),
            payload: payload.to_string(),
            etag: etag.map(str::to_string),
            fetched_at,
            expires_at,
        };
        if let Err(e) = self.db.admin().github_cache.put(&entry).await {
            tracing::warn!(error = %e, "github L2 cache put failed; entry stays L1-only");
        }
    }

    async fn touch(
        &self,
        key: &nagent_github::CacheStoreKey<'_>,
        fetched_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) {
        if let Err(e) = self
            .db
            .admin()
            .github_cache
            .touch(
                key.user_id,
                key.account,
                key.tool,
                key.args_hash,
                fetched_at,
                expires_at,
            )
            .await
        {
            tracing::warn!(error = %e, "github L2 cache touch failed (304 refresh lost)");
        }
    }

    async fn delete_expired(&self, before: DateTime<Utc>) {
        if let Err(e) = self.db.admin().github_cache.delete_expired(before).await {
            tracing::warn!(error = %e, "github L2 cache delete_expired failed");
        }
    }
}

/// Install the process-wide L2 store + the periodic sweeper when the
/// auth DB is available. Feature-gated on `github-agent` at the call
/// site. Idempotent and safe to call from tests that boot several
/// apps in one process (the global slot is a `RwLock`, last write
/// wins).
#[cfg(feature = "github-agent")]
pub fn install_global_cache_store(db: nagent_db::Db) -> Arc<DbGithubCacheStore> {
    let store = Arc::new(DbGithubCacheStore::new(db));
    nagent_github::set_global_cache_store(store.clone());
    // Sweep expired rows every 10 minutes so the table does not grow
    // forever on long-lived deployments.
    let sweeper = store.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(600));
        ticker.tick().await; // first tick is immediate; skip it
        loop {
            ticker.tick().await;
            sweeper.sweep_expired().await;
        }
    });
    tracing::info!(
        "github L2 persistent cache installed (github_cache table, sweeper every 10 min)"
    );
    store
}
