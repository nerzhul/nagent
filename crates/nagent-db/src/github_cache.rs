//! Persistent L2 cache for the GitHub REST client (plan
//! 1795894436141 residual §1) — the `github_cache` table.
//!
//! Shape mirrors [`crate::saved_prompts`]: an engine-agnostic
//! [`GithubCache`] enum owning the per-engine SQL. Every method
//! takes `user_id` explicitly (same posture as
//! [`crate::preferences`]), so the cache is naturally per-user
//! isolated; the account and tool are part of the primary key so
//! two tokens or two tools never share a row.
//!
//! The payloads are response **projections** (already LLM-shaped),
//! so no credential can leak into this table (AGENTS.md §6). The
//! `etag` column keeps the upstream `ETag` for `If-None-Match`
//! revalidation across restarts.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{GithubCacheRow, NewGithubCacheEntry};

#[derive(Debug, Clone)]
pub enum GithubCache {
    Sqlite(sqlite::SqliteGithubCache),
    Postgres(postgres::PgGithubCache),
}

impl GithubCache {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteGithubCache::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgGithubCache::new(p.clone())),
        }
    }

    /// Fetch one row by its full primary key. `Ok(None)` when the
    /// entry does not exist for this `(user, account, tool,
    /// args_hash)` — including another user's row, which is
    /// invisible because the filter is part of the key.
    pub async fn get(
        &self,
        user_id: Uuid,
        account: &str,
        tool: &str,
        args_hash: &str,
    ) -> Result<Option<GithubCacheRow>, Error> {
        match self {
            GithubCache::Sqlite(s) => s.get(user_id, account, tool, args_hash).await,
            GithubCache::Postgres(p) => p.get(user_id, account, tool, args_hash).await,
        }
    }

    /// Upsert one entry. `ON CONFLICT … DO UPDATE` keeps a re-fetch
    /// (or a 200 revalidation) on an existing key to a single
    /// statement on both engines.
    pub async fn put(&self, entry: &NewGithubCacheEntry) -> Result<(), Error> {
        match self {
            GithubCache::Sqlite(s) => s.put(entry).await,
            GithubCache::Postgres(p) => p.put(entry).await,
        }
    }

    /// Refresh `fetched_at` / `expires_at` of an existing entry
    /// after a `304 Not Modified` revalidation — no quota consumed,
    /// no payload rewrite. Returns the number of rows touched
    /// (0 = the key vanished in the meantime; the caller treats it
    /// as a plain miss).
    pub async fn touch(
        &self,
        user_id: Uuid,
        account: &str,
        tool: &str,
        args_hash: &str,
        fetched_at: chrono::DateTime<chrono::Utc>,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64, Error> {
        match self {
            GithubCache::Sqlite(s) => {
                s.touch(user_id, account, tool, args_hash, fetched_at, expires_at)
                    .await
            }
            GithubCache::Postgres(p) => {
                p.touch(user_id, account, tool, args_hash, fetched_at, expires_at)
                    .await
            }
        }
    }

    /// Delete every row whose `expires_at` is before `now`. Used
    /// by the periodic sweeper so the table does not grow forever
    /// on long-lived deployments. Returns the number of rows
    /// removed.
    pub async fn delete_expired(&self, now: chrono::DateTime<chrono::Utc>) -> Result<u64, Error> {
        match self {
            GithubCache::Sqlite(s) => s.delete_expired(now).await,
            GithubCache::Postgres(p) => p.delete_expired(now).await,
        }
    }
}

fn row_to_cache_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<GithubCacheRow, Error> {
    use sqlx::Row;
    Ok(GithubCacheRow {
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        account: row.try_get("account")?,
        tool: row.try_get("tool")?,
        args_hash: row.try_get("args_hash")?,
        payload: row.try_get("payload")?,
        etag: row.try_get("etag")?,
        fetched_at: parse_rfc3339(&row.try_get::<String, _>("fetched_at")?),
        expires_at: parse_rfc3339(&row.try_get::<String, _>("expires_at")?),
    })
}

fn row_to_cache_pg(row: &sqlx::postgres::PgRow) -> Result<GithubCacheRow, Error> {
    use sqlx::Row;
    Ok(GithubCacheRow {
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        account: row.try_get("account")?,
        tool: row.try_get("tool")?,
        args_hash: row.try_get("args_hash")?,
        payload: row.try_get("payload")?,
        etag: row.try_get("etag")?,
        fetched_at: parse_rfc3339(&row.try_get::<String, _>("fetched_at")?),
        expires_at: parse_rfc3339(&row.try_get::<String, _>("expires_at")?),
    })
}

fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now())
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{GithubCacheRow, NewGithubCacheEntry};

    use super::row_to_cache_sqlite;

    #[derive(Clone, Debug)]
    pub struct SqliteGithubCache {
        pub pool: SqlitePool,
    }

    impl SqliteGithubCache {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            account: &str,
            tool: &str,
            args_hash: &str,
        ) -> Result<Option<GithubCacheRow>, Error> {
            let row = sqlx::query(
                "SELECT user_id, account, tool, args_hash, payload, etag, fetched_at, expires_at \
                 FROM github_cache \
                 WHERE user_id = ? AND account = ? AND tool = ? AND args_hash = ?",
            )
            .bind(user_id.to_string())
            .bind(account)
            .bind(tool)
            .bind(args_hash)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_cache_sqlite).transpose()
        }

        pub async fn put(&self, e: &NewGithubCacheEntry) -> Result<(), Error> {
            sqlx::query(
                "INSERT INTO github_cache \
                    (user_id, account, tool, args_hash, payload, etag, fetched_at, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (user_id, account, tool, args_hash) DO UPDATE SET \
                    payload = excluded.payload, \
                    etag = excluded.etag, \
                    fetched_at = excluded.fetched_at, \
                    expires_at = excluded.expires_at",
            )
            .bind(e.user_id.to_string())
            .bind(&e.account)
            .bind(&e.tool)
            .bind(&e.args_hash)
            .bind(&e.payload)
            .bind(e.etag.as_deref())
            .bind(e.fetched_at.to_rfc3339())
            .bind(e.expires_at.to_rfc3339())
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn touch(
            &self,
            user_id: Uuid,
            account: &str,
            tool: &str,
            args_hash: &str,
            fetched_at: chrono::DateTime<chrono::Utc>,
            expires_at: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE github_cache SET fetched_at = ?, expires_at = ? \
                 WHERE user_id = ? AND account = ? AND tool = ? AND args_hash = ?",
            )
            .bind(fetched_at.to_rfc3339())
            .bind(expires_at.to_rfc3339())
            .bind(user_id.to_string())
            .bind(account)
            .bind(tool)
            .bind(args_hash)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn delete_expired(
            &self,
            now: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM github_cache WHERE expires_at < ?")
                .bind(now.to_rfc3339())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{GithubCacheRow, NewGithubCacheEntry};

    use super::row_to_cache_pg;

    #[derive(Clone, Debug)]
    pub struct PgGithubCache {
        pub pool: PgPool,
    }

    impl PgGithubCache {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            account: &str,
            tool: &str,
            args_hash: &str,
        ) -> Result<Option<GithubCacheRow>, Error> {
            let row = sqlx::query(
                "SELECT user_id, account, tool, args_hash, payload, etag, fetched_at, expires_at \
                 FROM github_cache \
                 WHERE user_id = $1 AND account = $2 AND tool = $3 AND args_hash = $4",
            )
            .bind(user_id.to_string())
            .bind(account)
            .bind(tool)
            .bind(args_hash)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_cache_pg).transpose()
        }

        pub async fn put(&self, e: &NewGithubCacheEntry) -> Result<(), Error> {
            sqlx::query(
                "INSERT INTO github_cache \
                    (user_id, account, tool, args_hash, payload, etag, fetched_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (user_id, account, tool, args_hash) DO UPDATE SET \
                    payload = excluded.payload, \
                    etag = excluded.etag, \
                    fetched_at = excluded.fetched_at, \
                    expires_at = excluded.expires_at",
            )
            .bind(e.user_id.to_string())
            .bind(&e.account)
            .bind(&e.tool)
            .bind(&e.args_hash)
            .bind(&e.payload)
            .bind(e.etag.as_deref())
            .bind(e.fetched_at.to_rfc3339())
            .bind(e.expires_at.to_rfc3339())
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn touch(
            &self,
            user_id: Uuid,
            account: &str,
            tool: &str,
            args_hash: &str,
            fetched_at: chrono::DateTime<chrono::Utc>,
            expires_at: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE github_cache SET fetched_at = $1, expires_at = $2 \
                 WHERE user_id = $3 AND account = $4 AND tool = $5 AND args_hash = $6",
            )
            .bind(fetched_at.to_rfc3339())
            .bind(expires_at.to_rfc3339())
            .bind(user_id.to_string())
            .bind(account)
            .bind(tool)
            .bind(args_hash)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn delete_expired(
            &self,
            now: chrono::DateTime<chrono::Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM github_cache WHERE expires_at < $1")
                .bind(now.to_rfc3339())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}
