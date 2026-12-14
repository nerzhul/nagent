//! Per-project learned-memory repository (consolidated plan §2.2 PM1).
//!
//! Mirrors [`crate::memories`] in shape: an engine-agnostic
//! [`ProjectMemories`] enum that owns the per-engine SQL, a
//! [`ScopedProjectMemories`] view that drops the `user_id` argument
//! from its per-row methods, and ciphertext-only row shapes — the
//! encryption key lives in `nagent-server` (`[auth.credentials].key`)
//! and decryption happens in the `ProjectMemorySource` adapter over
//! there.
//!
//! The difference from [`crate::memories`]: rows are keyed by
//! `project_key` (a normalized remote URL or a canonical path) instead
//! of `(subject, predicate)`, there is no dedup (each `project_memory_
//! store` call appends a row), and the only filter is the optional
//! `kind` (`fact` / `gotcha` / `decision` / `digest`). `project_key`
//! and `kind` stay plaintext so the recall query is a
//! `WHERE user_id = ? AND project_key = ?` index scan without
//! per-row decryption.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewProjectMemory, ProjectMemoryRow};

/// Maximum number of rows the recall path is allowed to return in one
/// pass. A project accumulates a bounded set of learned facts in v1
/// (hundreds at most), so this cap only guards against a pathological
/// table; the BM25 `project_recall` agent ranks a candidate set up to
/// this size and returns the caller's `limit` on top.
pub const RECALL_HARD_LIMIT: usize = 200;

#[derive(Debug, Clone)]
pub enum ProjectMemories {
    Sqlite(sqlite::SqliteProjectMemories),
    Postgres(postgres::PgProjectMemories),
}

impl ProjectMemories {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteProjectMemories::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgProjectMemories::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`. The returned
    /// [`ScopedProjectMemories`] drops the `user_id` argument on its
    /// per-row methods, so a caller holding a scoped view cannot
    /// accidentally drop the `WHERE user_id = ?` filter.
    pub fn for_user(&self, user_id: Uuid) -> ScopedProjectMemories {
        ScopedProjectMemories {
            inner: self.clone(),
            user_id,
        }
    }

    /// Store one (already-encrypted) project memory for `user_id`
    /// under `project_key`. Each call appends a new row (no dedup —
    /// the LLM forgets stale entries through `project_memory_forget`).
    pub async fn store(&self, user_id: Uuid, req: NewProjectMemory) -> Result<Uuid, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.store(user_id, req).await,
            ProjectMemories::Postgres(s) => s.store(user_id, req).await,
        }
    }

    /// Recall up to `limit` rows for `user_id` under `project_key`,
    /// optionally filtered by `kind`. The returned rows are ordered by
    /// `confidence DESC, last_used_at DESC NULLS LAST, created_at DESC`
    /// (the same ordering the auto-injected block uses) and carry raw
    /// ciphertext — decryption + BM25 ranking is the caller's job (the
    /// `ProjectMemorySource` adapter in `nagent-server`).
    ///
    /// The query bumps `last_used_at` to the current timestamp on every
    /// row it surfaces, in the same pass as the fetch.
    pub async fn recall(
        &self,
        user_id: Uuid,
        project_key: &str,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        let bounded = limit.min(RECALL_HARD_LIMIT);
        match self {
            ProjectMemories::Sqlite(s) => s.recall(user_id, project_key, kind, bounded).await,
            ProjectMemories::Postgres(s) => s.recall(user_id, project_key, kind, bounded).await,
        }
    }

    /// Forget one project memory by id. The cross-user attempt
    /// (forgetting another user's row) is refused with `Ok(0)` so a
    /// caller cannot tell "exists but other user" from "does not
    /// exist" (matches the [`crate::memories`] cross-user pattern).
    pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.forget(user_id, id).await,
            ProjectMemories::Postgres(s) => s.forget(user_id, id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedProjectMemories {
    inner: ProjectMemories,
    user_id: Uuid,
}

impl ScopedProjectMemories {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn store(&self, req: NewProjectMemory) -> Result<Uuid, Error> {
        self.inner.store(self.user_id, req).await
    }

    pub async fn recall(
        &self,
        project_key: &str,
        kind: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        self.inner
            .recall(self.user_id, project_key, kind, limit)
            .await
    }

    pub async fn forget(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.forget(self.user_id, id).await
    }
}

pub(crate) mod sqlite {
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewProjectMemory, ProjectMemoryRow};

    #[derive(Clone, Debug)]
    pub struct SqliteProjectMemories {
        pub pool: SqlitePool,
    }

    impl SqliteProjectMemories {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn store(&self, user_id: Uuid, req: NewProjectMemory) -> Result<Uuid, Error> {
            let id = Uuid::new_v4();
            let expires_at = req.expires_at.map(|d| d.to_rfc3339());
            sqlx::query(
                "INSERT INTO project_memories \
                    (id, user_id, project_key, kind, \
                     content_nonce, content_ciphertext, \
                     confidence, source_session_id, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.project_key)
            .bind(&req.kind)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(req.source_session_id.as_deref())
            .bind(expires_at.as_deref())
            .execute(&self.pool)
            .await?;
            Ok(id)
        }

        pub async fn recall(
            &self,
            user_id: Uuid,
            project_key: &str,
            kind: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let kind_pat = kind.map(escape_like);
            let kind_ref = kind_pat.as_deref();
            let rows = sqlx::query(
                "SELECT id, project_key, kind, \
                        content_nonce, content_ciphertext, \
                        confidence, source_session_id, \
                        created_at, last_used_at, expires_at \
                 FROM project_memories \
                 WHERE user_id = ? AND project_key = ? \
                   AND (? IS NULL OR kind LIKE ? ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(kind_ref)
            .bind(kind_ref)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| {
                    Ok::<ProjectMemoryRow, Error>(ProjectMemoryRow {
                        id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
                        project_key: r.try_get("project_key")?,
                        kind: r.try_get("kind")?,
                        content_nonce: r.try_get("content_nonce")?,
                        content_ciphertext: r.try_get("content_ciphertext")?,
                        confidence: r.try_get::<f64, _>("confidence")? as f32,
                        source_session_id: r.try_get("source_session_id")?,
                        created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
                        last_used_at: r
                            .try_get::<Option<String>, _>("last_used_at")?
                            .map(|s| parse_rfc3339(&s)),
                        expires_at: r
                            .try_get::<Option<String>, _>("expires_at")?
                            .map(|s| parse_rfc3339(&s)),
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;

            if !parsed.is_empty() {
                let ids: Vec<String> = parsed.iter().map(|r| r.id.to_string()).collect();
                let placeholders = std::iter::repeat_n("?", ids.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "UPDATE project_memories SET last_used_at = CURRENT_TIMESTAMP \
                     WHERE user_id = ? AND id IN ({})",
                    placeholders
                );
                // sqlx 0.9 requires a `SqlSafeStr` query string; the
                // placeholder list is built above, so opt out of the
                // static-literal check explicitly.
                let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(user_id.to_string());
                for id in &ids {
                    q = q.bind(id);
                }
                q.execute(&self.pool).await?;
            }
            Ok(parsed)
        }

        pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM project_memories WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }

    fn escape_like(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '\\' | '%' | '_' => {
                    out.push('\\');
                    out.push(c);
                }
                other => out.push(other),
            }
        }
        out
    }

    fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::{DateTime, Utc};
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    }
}

pub(crate) mod postgres {
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewProjectMemory, ProjectMemoryRow};

    #[derive(Clone, Debug)]
    pub struct PgProjectMemories {
        pub pool: PgPool,
    }

    impl PgProjectMemories {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn store(&self, user_id: Uuid, req: NewProjectMemory) -> Result<Uuid, Error> {
            let id = Uuid::new_v4();
            let expires_at = req.expires_at.map(|d| d.to_rfc3339());
            sqlx::query(
                "INSERT INTO project_memories \
                    (id, user_id, project_key, kind, \
                     content_nonce, content_ciphertext, \
                     confidence, source_session_id, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(id)
            .bind(user_id)
            .bind(&req.project_key)
            .bind(&req.kind)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(req.source_session_id.as_deref())
            .bind(expires_at.as_deref())
            .execute(&self.pool)
            .await?;
            Ok(id)
        }

        pub async fn recall(
            &self,
            user_id: Uuid,
            project_key: &str,
            kind: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let kind_pat = kind.map(escape_like);
            let rows = sqlx::query(
                "SELECT id, project_key, kind, \
                        content_nonce, content_ciphertext, \
                        confidence, source_session_id, \
                        created_at, last_used_at, expires_at \
                 FROM project_memories \
                 WHERE user_id = $1 AND project_key = $2 \
                   AND ($3::text IS NULL OR kind LIKE $3 ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT $4",
            )
            .bind(user_id)
            .bind(project_key)
            .bind(kind_pat.as_deref())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| {
                    Ok::<ProjectMemoryRow, Error>(ProjectMemoryRow {
                        id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
                        project_key: r.try_get("project_key")?,
                        kind: r.try_get("kind")?,
                        content_nonce: r.try_get("content_nonce")?,
                        content_ciphertext: r.try_get("content_ciphertext")?,
                        confidence: r.try_get::<f64, _>("confidence")? as f32,
                        source_session_id: r.try_get("source_session_id")?,
                        created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
                        last_used_at: r
                            .try_get::<Option<String>, _>("last_used_at")?
                            .map(|s| parse_rfc3339(&s)),
                        expires_at: r
                            .try_get::<Option<String>, _>("expires_at")?
                            .map(|s| parse_rfc3339(&s)),
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;

            if !parsed.is_empty() {
                let ids: Vec<Uuid> = parsed.iter().map(|r| r.id).collect();
                sqlx::query(
                    "UPDATE project_memories SET last_used_at = CURRENT_TIMESTAMP \
                     WHERE user_id = $1 AND id = ANY($2::uuid[])",
                )
                .bind(user_id)
                .bind(&ids)
                .execute(&self.pool)
                .await?;
            }
            Ok(parsed)
        }

        pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM project_memories WHERE user_id = $1 AND id = $2")
                .bind(user_id)
                .bind(id)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }

    fn escape_like(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '\\' | '%' | '_' => {
                    out.push('\\');
                    out.push(c);
                }
                other => out.push(other),
            }
        }
        out
    }

    fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::{DateTime, Utc};
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    }
}
