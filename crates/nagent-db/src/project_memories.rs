//! Per-project learned-memory repository.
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
//! of `(subject, predicate)`, and the only filter is the optional
//! `kind` (`fact` / `gotcha` / `decision` / `digest`). `project_key`
//! and `kind` stay plaintext so the recall query is a
//! `WHERE user_id = ? AND project_key = ?` index scan without
//! per-row decryption.
//!
//! Since migration 0050 (PM2 session digests + X5 memory browser) the
//! repository also owns:
//!
//! - `upsert_automatic_digest` — the ONE refreshable automatic digest
//!   per `(user, project, source session)`, guarded by a partial
//!   unique index;
//! - the browser surface — `get_detail` / `update` (optimistic
//!   revision), `list_meta` / `project_summaries` (metadata-only),
//!   `list_rows_capped` (bounded search candidates);
//! - `recall_injectable` — the auto-injected-block recall that
//!   excludes `digest` rows;
//! - `latest_digest_excluding` — the cross-session handoff lookup;
//! - `decay_stale` — the PM3 consolidation decay for project
//!   memories.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{
    NewAutomaticDigest, NewProjectMemory, ProjectMemoryMeta, ProjectMemoryRow,
    ProjectMemoryUpdateRequest, ProjectSummary,
};

/// Maximum number of rows the recall path is allowed to return in one
/// pass. A project accumulates a bounded set of learned facts in v1
/// (hundreds at most), so this cap only guards against a pathological
/// table; the BM25 `project_recall` agent ranks a candidate set up to
/// this size and returns the caller's `limit` on top.
pub const RECALL_HARD_LIMIT: usize = 200;

/// Hard cap on one browser metadata page (migration 0050, X5).
pub const META_PAGE_HARD_LIMIT: usize = 200;

/// Hard cap on the server-side search candidate set (migration 0050,
/// X5): the browser search decrypts at most this many rows per query.
pub const SEARCH_CANDIDATE_HARD_LIMIT: usize = 256;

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
    /// Stored rows are `origin = 'manual'`.
    pub async fn store(&self, user_id: Uuid, req: NewProjectMemory) -> Result<Uuid, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.store(user_id, req).await,
            ProjectMemories::Postgres(s) => s.store(user_id, req).await,
        }
    }

    /// Insert or refresh the ONE automatic session digest of
    /// `(user, project, source_session)` (migration 0050, PM2). The
    /// partial unique index on
    /// `(user_id, project_key, source_session_id)` — restricted to
    /// `kind = 'digest' AND origin = 'automatic'` — makes repeated
    /// refreshes for the same session update the existing row instead
    /// of appending duplicates, on both engines and under concurrent
    /// compaction requests. The upsert preserves `id` / `created_at`,
    /// replaces the ciphertext + confidence, and stamps `updated_at`.
    /// Returns the row id.
    pub async fn upsert_automatic_digest(
        &self,
        user_id: Uuid,
        req: NewAutomaticDigest,
    ) -> Result<Uuid, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.upsert_automatic_digest(user_id, req).await,
            ProjectMemories::Postgres(s) => s.upsert_automatic_digest(user_id, req).await,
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

    /// The auto-injected-block variant of [`Self::recall`]: identical
    /// ordering + `last_used_at` bump, but `kind = 'digest'` rows are
    /// excluded (plan 1797586592010 §3.3 — digests have their own
    /// fenced block and must not crowd out facts / gotchas inside the
    /// `<project_memory>` block).
    pub async fn recall_injectable(
        &self,
        user_id: Uuid,
        project_key: &str,
        limit: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        let bounded = limit.min(RECALL_HARD_LIMIT);
        match self {
            ProjectMemories::Sqlite(s) => s.recall_injectable(user_id, project_key, bounded).await,
            ProjectMemories::Postgres(s) => {
                s.recall_injectable(user_id, project_key, bounded).await
            }
        }
    }

    /// The latest digest of `project_key` whose `source_session_id`
    /// differs from `exclude_session_id` (the cross-session handoff
    /// lookup, plan §3.3). Ordering is
    /// `COALESCE(updated_at, created_at) DESC` — the digest revision,
    /// not confidence, so confidence decay never hides the latest
    /// handoff. `Ok(None)` when the project has no other-session
    /// digest.
    pub async fn latest_digest_excluding(
        &self,
        user_id: Uuid,
        project_key: &str,
        exclude_session_id: Option<&str>,
    ) -> Result<Option<ProjectMemoryRow>, Error> {
        match self {
            ProjectMemories::Sqlite(s) => {
                s.latest_digest_excluding(user_id, project_key, exclude_session_id)
                    .await
            }
            ProjectMemories::Postgres(s) => {
                s.latest_digest_excluding(user_id, project_key, exclude_session_id)
                    .await
            }
        }
    }

    /// The digest of `project_key` whose `source_session_id` is
    /// exactly `session_id` — manual OR automatic (the archive
    /// ensure-digest existence check, plan §3.1: "if a manual or
    /// automatic digest already exists, it does nothing"). Ordering is
    /// the digest revision, `DESC LIMIT 1`, so a session edited into a
    /// manual digest plus a fresh automatic row resolves to the newest
    /// one. `Ok(None)` when the session has no digest.
    pub async fn digest_for_session(
        &self,
        user_id: Uuid,
        project_key: &str,
        session_id: &str,
    ) -> Result<Option<ProjectMemoryRow>, Error> {
        match self {
            ProjectMemories::Sqlite(s) => {
                s.digest_for_session(user_id, project_key, session_id).await
            }
            ProjectMemories::Postgres(s) => {
                s.digest_for_session(user_id, project_key, session_id).await
            }
        }
    }

    /// Id-addressed full row (ciphertext included) for the browser
    /// detail path. `Ok(None)` for a foreign or missing id — the two
    /// are indistinguishable, so the route layer maps both to 404.
    pub async fn get_detail(
        &self,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<Option<ProjectMemoryRow>, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.get_detail(user_id, id).await,
            ProjectMemories::Postgres(s) => s.get_detail(user_id, id).await,
        }
    }

    /// Edit one project memory with an optimistic revision check
    /// (migration 0050). `project_key` / `source_session_id` are
    /// immutable; every browser edit flips `origin` to `manual` (so a
    /// later automatic digest refresh inserts a fresh row instead of
    /// overwriting the curated edit) and stamps `updated_at`. A stale
    /// revision or a foreign / missing id affects zero rows and
    /// returns `Ok(None)`; on success `Ok(Some(new_revision))`
    /// returns the fresh opaque token.
    pub async fn update(
        &self,
        user_id: Uuid,
        id: Uuid,
        req: ProjectMemoryUpdateRequest,
        expected_revision: &str,
    ) -> Result<Option<String>, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.update(user_id, id, req, expected_revision).await,
            ProjectMemories::Postgres(s) => s.update(user_id, id, req, expected_revision).await,
        }
    }

    /// Metadata-only list for the X5 browser (migration 0050):
    /// optionally filtered by `project_key` and `kind`, paginated
    /// deterministically (`created_at DESC, id DESC`). No ciphertext.
    pub async fn list_meta(
        &self,
        user_id: Uuid,
        project_key: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ProjectMemoryMeta>, Error> {
        let bounded = limit.min(META_PAGE_HARD_LIMIT);
        match self {
            ProjectMemories::Sqlite(s) => {
                s.list_meta(user_id, project_key, kind, bounded, offset)
                    .await
            }
            ProjectMemories::Postgres(s) => {
                s.list_meta(user_id, project_key, kind, bounded, offset)
                    .await
            }
        }
    }

    /// The number of rows matching the same filter as [`list_meta`] —
    /// the browser pager's true total (the page length is NOT the
    /// total).
    pub async fn count_meta(
        &self,
        user_id: Uuid,
        project_key: Option<&str>,
        kind: Option<&str>,
    ) -> Result<i64, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.count_meta(user_id, project_key, kind).await,
            ProjectMemories::Postgres(s) => s.count_meta(user_id, project_key, kind).await,
        }
    }

    /// Per-project summaries for the browser's project selector:
    /// distinct `project_key` values with row counts and the latest
    /// creation timestamp. No content.
    pub async fn project_summaries(&self, user_id: Uuid) -> Result<Vec<ProjectSummary>, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.project_summaries(user_id).await,
            ProjectMemories::Postgres(s) => s.project_summaries(user_id).await,
        }
    }

    /// Bounded candidate set for the server-side value search: up to
    /// `cap` FULL rows (ciphertext included), newest first, optionally
    /// scoped to one project. The caller decrypts at most this many
    /// rows and BM25-ranks them (plan §3.2).
    pub async fn list_rows_capped(
        &self,
        user_id: Uuid,
        project_key: Option<&str>,
        cap: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        let bounded = cap.min(SEARCH_CANDIDATE_HARD_LIMIT);
        match self {
            ProjectMemories::Sqlite(s) => s.list_rows_capped(user_id, project_key, bounded).await,
            ProjectMemories::Postgres(s) => s.list_rows_capped(user_id, project_key, bounded).await,
        }
    }

    /// Decay the confidence of every STALE project memory of
    /// `user_id`: rows whose `last_used_at` is older than `cutoff` (a
    /// UTC `YYYY-MM-DD HH:MM:SS` string — the same
    /// lexicographic-compare convention [`crate::memories`] uses — or
    /// `NULL`, never recalled). Each affected row's confidence becomes
    /// `max(confidence * factor, floor)`. Returns the number of rows
    /// decayed. Powers the PM3 consolidation job for project memories
    /// (plan 1797586592010 §5.5).
    pub async fn decay_stale(
        &self,
        user_id: Uuid,
        factor: f64,
        floor: f64,
        cutoff: &str,
    ) -> Result<u64, Error> {
        match self {
            ProjectMemories::Sqlite(s) => s.decay_stale(user_id, factor, floor, cutoff).await,
            ProjectMemories::Postgres(s) => s.decay_stale(user_id, factor, floor, cutoff).await,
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

    pub async fn upsert_automatic_digest(&self, req: NewAutomaticDigest) -> Result<Uuid, Error> {
        self.inner.upsert_automatic_digest(self.user_id, req).await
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

    pub async fn recall_injectable(
        &self,
        project_key: &str,
        limit: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        self.inner
            .recall_injectable(self.user_id, project_key, limit)
            .await
    }

    pub async fn latest_digest_excluding(
        &self,
        project_key: &str,
        exclude_session_id: Option<&str>,
    ) -> Result<Option<ProjectMemoryRow>, Error> {
        self.inner
            .latest_digest_excluding(self.user_id, project_key, exclude_session_id)
            .await
    }

    pub async fn digest_for_session(
        &self,
        project_key: &str,
        session_id: &str,
    ) -> Result<Option<ProjectMemoryRow>, Error> {
        self.inner
            .digest_for_session(self.user_id, project_key, session_id)
            .await
    }

    pub async fn get_detail(&self, id: Uuid) -> Result<Option<ProjectMemoryRow>, Error> {
        self.inner.get_detail(self.user_id, id).await
    }

    pub async fn update(
        &self,
        id: Uuid,
        req: ProjectMemoryUpdateRequest,
        expected_revision: &str,
    ) -> Result<Option<String>, Error> {
        self.inner
            .update(self.user_id, id, req, expected_revision)
            .await
    }

    pub async fn list_meta(
        &self,
        project_key: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ProjectMemoryMeta>, Error> {
        self.inner
            .list_meta(self.user_id, project_key, kind, limit, offset)
            .await
    }

    pub async fn count_meta(
        &self,
        project_key: Option<&str>,
        kind: Option<&str>,
    ) -> Result<i64, Error> {
        self.inner.count_meta(self.user_id, project_key, kind).await
    }

    pub async fn project_summaries(&self) -> Result<Vec<ProjectSummary>, Error> {
        self.inner.project_summaries(self.user_id).await
    }

    pub async fn list_rows_capped(
        &self,
        project_key: Option<&str>,
        cap: usize,
    ) -> Result<Vec<ProjectMemoryRow>, Error> {
        self.inner
            .list_rows_capped(self.user_id, project_key, cap)
            .await
    }

    pub async fn decay_stale(&self, factor: f64, floor: f64, cutoff: &str) -> Result<u64, Error> {
        self.inner
            .decay_stale(self.user_id, factor, floor, cutoff)
            .await
    }

    pub async fn forget(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.forget(self.user_id, id).await
    }
}

pub(crate) mod sqlite {
    use chrono::Utc;
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{
        NewAutomaticDigest, NewProjectMemory, ProjectMemoryMeta, ProjectMemoryRow,
        ProjectMemoryUpdateRequest, ProjectSummary,
    };

    /// The full row projection shared by every full-row query: the
    /// schema columns plus the opaque revision token (migration
    /// 0050). Kept as a const so the `format!`-built queries below
    /// stay readable.
    const PROJECTION: &str = "id, project_key, kind, origin, \
         content_nonce, content_ciphertext, \
         confidence, source_session_id, \
         created_at, updated_at, last_used_at, expires_at, \
         COALESCE(updated_at, created_at) AS revision";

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

        pub async fn upsert_automatic_digest(
            &self,
            user_id: Uuid,
            req: NewAutomaticDigest,
        ) -> Result<Uuid, Error> {
            let id = Uuid::new_v4();
            let now = now_stamp();
            // The conflict target + WHERE mirror the partial unique
            // index from migration 0050 exactly — sqlite only matches
            // a partial-index upsert when the predicate is repeated
            // here. `id` / `created_at` are deliberately absent from
            // the DO UPDATE set: a refresh keeps the row's identity.
            let row = sqlx::query(
                "INSERT INTO project_memories \
                     (id, user_id, project_key, kind, origin, \
                      content_nonce, content_ciphertext, \
                      confidence, source_session_id, updated_at) \
                 VALUES (?, ?, ?, 'digest', 'automatic', ?, ?, ?, ?, ?) \
                 ON CONFLICT(user_id, project_key, source_session_id) \
                     WHERE kind = 'digest' AND origin = 'automatic' \
                         AND source_session_id IS NOT NULL \
                 DO UPDATE SET \
                     content_nonce = excluded.content_nonce, \
                     content_ciphertext = excluded.content_ciphertext, \
                     confidence = excluded.confidence, \
                     updated_at = excluded.updated_at \
                 RETURNING id",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.project_key)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(req.source_session_id.to_string())
            .bind(&now)
            .fetch_one(&self.pool)
            .await?;
            let stored: String = row.try_get("id")?;
            Ok(Uuid::parse_str(&stored)?)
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
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND project_key = ? \
                   AND (? IS NULL OR kind LIKE ? ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT ?"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(kind_ref)
            .bind(kind_ref)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            bump_last_used(&self.pool, &parsed, &user_id.to_string()).await?;
            Ok(parsed)
        }

        pub async fn recall_injectable(
            &self,
            user_id: Uuid,
            project_key: &str,
            limit: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND project_key = ? AND kind != 'digest' \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT ?"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            bump_last_used(&self.pool, &parsed, &user_id.to_string()).await?;
            Ok(parsed)
        }

        pub async fn latest_digest_excluding(
            &self,
            user_id: Uuid,
            project_key: &str,
            exclude_session_id: Option<&str>,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND project_key = ? AND kind = 'digest' \
                   AND (? IS NULL OR source_session_id IS NULL OR source_session_id != ?) \
                 ORDER BY COALESCE(updated_at, created_at) DESC, created_at DESC \
                 LIMIT 1"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(exclude_session_id)
            .bind(exclude_session_id)
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn digest_for_session(
            &self,
            user_id: Uuid,
            project_key: &str,
            session_id: &str,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND project_key = ? AND kind = 'digest' \
                   AND source_session_id = ? \
                 ORDER BY COALESCE(updated_at, created_at) DESC, created_at DESC \
                 LIMIT 1"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn get_detail(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND id = ?"
            )))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: ProjectMemoryUpdateRequest,
            expected_revision: &str,
        ) -> Result<Option<String>, Error> {
            let now = now_stamp();
            // Every browser edit flips `origin` to `manual`: a curated
            // edit must never be overwritten by a later automatic
            // refresh (which then inserts a fresh row — the partial
            // index no longer covers a `manual` row).
            let row = sqlx::query(
                "UPDATE project_memories SET \
                     kind = ?, origin = 'manual', \
                     content_nonce = ?, content_ciphertext = ?, \
                     confidence = ?, updated_at = ? \
                 WHERE user_id = ? AND id = ? \
                   AND COALESCE(updated_at, created_at) = ? \
                 RETURNING COALESCE(updated_at, created_at) AS revision",
            )
            .bind(&req.kind)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(&now)
            .bind(user_id.to_string())
            .bind(id.to_string())
            .bind(expected_revision)
            .fetch_optional(&self.pool)
            .await?;
            Ok(row
                .map(|r| r.try_get::<String, _>("revision"))
                .transpose()?)
        }

        pub async fn list_meta(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            kind: Option<&str>,
            limit: usize,
            offset: usize,
        ) -> Result<Vec<ProjectMemoryMeta>, Error> {
            let rows = sqlx::query(
                "SELECT id, project_key, kind, origin, confidence, \
                        source_session_id, created_at, updated_at, last_used_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM project_memories \
                 WHERE user_id = ? \
                   AND (? IS NULL OR project_key = ?) \
                   AND (? IS NULL OR kind = ?) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ? OFFSET ?",
            )
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(project_key)
            .bind(kind)
            .bind(kind)
            .bind(limit as i64)
            .bind(offset as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_project_meta(&r)).collect()
        }

        pub async fn count_meta(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            kind: Option<&str>,
        ) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS count \
                 FROM project_memories \
                 WHERE user_id = ? \
                   AND (? IS NULL OR project_key = ?) \
                   AND (? IS NULL OR kind = ?)",
            )
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(project_key)
            .bind(kind)
            .bind(kind)
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get("count")?)
        }

        pub async fn project_summaries(&self, user_id: Uuid) -> Result<Vec<ProjectSummary>, Error> {
            let rows = sqlx::query(
                "SELECT project_key, COUNT(*) AS count, \
                        MAX(created_at) AS latest_created_at \
                 FROM project_memories \
                 WHERE user_id = ? \
                 GROUP BY project_key \
                 ORDER BY latest_created_at DESC, project_key ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| {
                    Ok(ProjectSummary {
                        project_key: r.try_get("project_key")?,
                        count: r.try_get("count")?,
                        latest_created_at: r.try_get("latest_created_at")?,
                    })
                })
                .collect()
        }

        pub async fn list_rows_capped(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            cap: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = ? AND (? IS NULL OR project_key = ?) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ?"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(project_key)
            .bind(cap as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn decay_stale(
            &self,
            user_id: Uuid,
            factor: f64,
            floor: f64,
            cutoff: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE project_memories SET confidence = MAX(confidence * ?, ?) \
                 WHERE user_id = ? AND (last_used_at IS NULL OR last_used_at < ?)",
            )
            .bind(factor)
            .bind(floor)
            .bind(user_id.to_string())
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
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

    /// Bump `last_used_at` on the rows a recall surfaced (same
    /// contract as the [`crate::memories`] recall bump).
    async fn bump_last_used(
        pool: &SqlitePool,
        rows: &[ProjectMemoryRow],
        user_id: &str,
    ) -> Result<(), Error> {
        if rows.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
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
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(user_id);
        for id in &ids {
            q = q.bind(id);
        }
        q.execute(pool).await?;
        Ok(())
    }

    fn row_to_project_memory(r: &sqlx::sqlite::SqliteRow) -> Result<ProjectMemoryRow, Error> {
        Ok(ProjectMemoryRow {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            project_key: r.try_get("project_key")?,
            kind: r.try_get("kind")?,
            origin: r.try_get("origin")?,
            content_nonce: r.try_get("content_nonce")?,
            content_ciphertext: r.try_get("content_ciphertext")?,
            confidence: r.try_get::<f64, _>("confidence")? as f32,
            source_session_id: r.try_get("source_session_id")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            updated_at: r
                .try_get::<Option<String>, _>("updated_at")?
                .map(|s| parse_rfc3339(&s)),
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            expires_at: r
                .try_get::<Option<String>, _>("expires_at")?
                .map(|s| parse_rfc3339(&s)),
            revision: r.try_get("revision")?,
        })
    }

    fn row_to_project_meta(r: &sqlx::sqlite::SqliteRow) -> Result<ProjectMemoryMeta, Error> {
        Ok(ProjectMemoryMeta {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            project_key: r.try_get("project_key")?,
            kind: r.try_get("kind")?,
            origin: r.try_get("origin")?,
            confidence: r.try_get::<f64, _>("confidence")? as f32,
            source_session_id: r.try_get("source_session_id")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            updated_at: r
                .try_get::<Option<String>, _>("updated_at")?
                .map(|s| parse_rfc3339(&s)),
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            revision: r.try_get("revision")?,
        })
    }

    /// The `updated_at` / revision stamp: the SQLite `CURRENT_TIMESTAMP`
    /// shape (`YYYY-MM-DD HH:MM:SS`, so it stays lexicographically
    /// comparable with `created_at`) plus a fixed-width microsecond
    /// fraction, so two writes never share a revision token in
    /// practice. The revision is an opaque token — the precision only
    /// matters for uniqueness, never for display.
    fn now_stamp() -> String {
        let now = Utc::now();
        format!(
            "{}.{:06}",
            now.format("%Y-%m-%d %H:%M:%S"),
            now.timestamp_subsec_micros()
        )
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

    /// Tolerant timestamp parse — see the [`crate::memories`] copy.
    fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::{DateTime, NaiveDateTime, Utc};
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return dt.with_timezone(&Utc);
        }
        let mut normalized = s.replace(' ', "T");
        if let Some((head, sign, hours)) = split_bare_offset(&normalized) {
            normalized = format!("{head}{sign}{hours}:00");
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return dt.with_timezone(&Utc);
        }
        for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
                return naive.and_utc();
            }
        }
        Utc::now()
    }

    /// Split a trailing bare `±HH` offset off `s` — see the
    /// [`crate::memories`] copy.
    fn split_bare_offset(s: &str) -> Option<(String, char, String)> {
        if s.len() < 3 {
            return None;
        }
        let sign = match s.as_bytes()[s.len() - 3] {
            b'+' => '+',
            b'-' => '-',
            _ => return None,
        };
        let hours = &s[s.len() - 2..];
        if hours.len() != 2 || !hours.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((s[..s.len() - 3].to_string(), sign, hours.to_string()))
    }
}

pub(crate) mod postgres {
    use chrono::Utc;
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{
        NewAutomaticDigest, NewProjectMemory, ProjectMemoryMeta, ProjectMemoryRow,
        ProjectMemoryUpdateRequest, ProjectSummary,
    };

    /// The full row projection shared by every full-row query — the
    /// `sqlite` module's `PROJECTION` verbatim (placeholder-free).
    const PROJECTION: &str = "id, project_key, kind, origin, \
         content_nonce, content_ciphertext, \
         confidence, source_session_id, \
         created_at, updated_at, last_used_at, expires_at, \
         COALESCE(updated_at, created_at) AS revision";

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

        pub async fn upsert_automatic_digest(
            &self,
            user_id: Uuid,
            req: NewAutomaticDigest,
        ) -> Result<Uuid, Error> {
            let id = Uuid::new_v4();
            let now = now_stamp();
            // The conflict target + index predicate mirror migration
            // 0050's partial unique index exactly — postgres only
            // matches a partial-index upsert when the predicate is
            // repeated here. `id` / `created_at` are deliberately
            // absent from the DO UPDATE set: a refresh keeps the row's
            // identity.
            let row = sqlx::query(
                "INSERT INTO project_memories \
                     (id, user_id, project_key, kind, origin, \
                      content_nonce, content_ciphertext, \
                      confidence, source_session_id, updated_at) \
                 VALUES ($1, $2, $3, 'digest', 'automatic', $4, $5, $6, $7, $8) \
                 ON CONFLICT (user_id, project_key, source_session_id) \
                     WHERE kind = 'digest' AND origin = 'automatic' \
                         AND source_session_id IS NOT NULL \
                 DO UPDATE SET \
                     content_nonce = excluded.content_nonce, \
                     content_ciphertext = excluded.content_ciphertext, \
                     confidence = excluded.confidence, \
                     updated_at = excluded.updated_at \
                 RETURNING id",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.project_key)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(req.source_session_id)
            .bind(&now)
            .fetch_one(&self.pool)
            .await?;
            let stored: String = row.try_get("id")?;
            Ok(Uuid::parse_str(&stored)?)
        }

        pub async fn recall(
            &self,
            user_id: Uuid,
            project_key: &str,
            kind: Option<&str>,
            limit: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let kind_pat = kind.map(escape_like);
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND project_key = $2 \
                   AND ($3::text IS NULL OR kind LIKE $3 ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT $4"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(kind_pat.as_deref())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            if !parsed.is_empty() {
                let ids: Vec<String> = parsed.iter().map(|r| r.id.to_string()).collect();
                sqlx::query(
                    "UPDATE project_memories SET last_used_at = $3 \
                     WHERE user_id = $1 AND id = ANY($2::text[])",
                )
                .bind(user_id.to_string())
                .bind(&ids)
                .bind(chrono::Utc::now().to_rfc3339())
                .execute(&self.pool)
                .await?;
            }
            Ok(parsed)
        }

        pub async fn recall_injectable(
            &self,
            user_id: Uuid,
            project_key: &str,
            limit: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND project_key = $2 AND kind <> 'digest' \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT $3"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            if !parsed.is_empty() {
                let ids: Vec<String> = parsed.iter().map(|r| r.id.to_string()).collect();
                sqlx::query(
                    "UPDATE project_memories SET last_used_at = $3 \
                     WHERE user_id = $1 AND id = ANY($2::text[])",
                )
                .bind(user_id.to_string())
                .bind(&ids)
                .bind(chrono::Utc::now().to_rfc3339())
                .execute(&self.pool)
                .await?;
            }
            Ok(parsed)
        }

        pub async fn latest_digest_excluding(
            &self,
            user_id: Uuid,
            project_key: &str,
            exclude_session_id: Option<&str>,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND project_key = $2 AND kind = 'digest' \
                   AND ($3::text IS NULL OR source_session_id IS DISTINCT FROM $3) \
                 ORDER BY COALESCE(updated_at, created_at) DESC, created_at DESC \
                 LIMIT 1"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(exclude_session_id)
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn digest_for_session(
            &self,
            user_id: Uuid,
            project_key: &str,
            session_id: &str,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND project_key = $2 AND kind = 'digest' \
                   AND source_session_id = $3 \
                 ORDER BY COALESCE(updated_at, created_at) DESC, created_at DESC \
                 LIMIT 1"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn get_detail(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<ProjectMemoryRow>, Error> {
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND id = $2"
            )))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_project_memory(&r)).transpose()
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: ProjectMemoryUpdateRequest,
            expected_revision: &str,
        ) -> Result<Option<String>, Error> {
            let now = now_stamp();
            // Every browser edit flips `origin` to `manual` — see the
            // `sqlite` module's copy for the rationale.
            let row = sqlx::query(
                "UPDATE project_memories SET \
                     kind = $1, origin = 'manual', \
                     content_nonce = $2, content_ciphertext = $3, \
                     confidence = $4, updated_at = $5 \
                 WHERE user_id = $6 AND id = $7 \
                   AND COALESCE(updated_at, created_at) = $8 \
                 RETURNING COALESCE(updated_at, created_at) AS revision",
            )
            .bind(&req.kind)
            .bind(&req.content_nonce)
            .bind(&req.content_ciphertext)
            .bind(req.confidence)
            .bind(&now)
            .bind(user_id.to_string())
            .bind(id.to_string())
            .bind(expected_revision)
            .fetch_optional(&self.pool)
            .await?;
            Ok(row
                .map(|r| r.try_get::<String, _>("revision"))
                .transpose()?)
        }

        pub async fn list_meta(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            kind: Option<&str>,
            limit: usize,
            offset: usize,
        ) -> Result<Vec<ProjectMemoryMeta>, Error> {
            let rows = sqlx::query(
                "SELECT id, project_key, kind, origin, confidence, \
                        source_session_id, created_at, updated_at, last_used_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM project_memories \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL OR project_key = $2) \
                   AND ($3::text IS NULL OR kind = $3) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT $4 OFFSET $5",
            )
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(kind)
            .bind(limit as i64)
            .bind(offset as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_project_meta(&r)).collect()
        }

        pub async fn count_meta(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            kind: Option<&str>,
        ) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS count \
                 FROM project_memories \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL OR project_key = $2) \
                   AND ($3::text IS NULL OR kind = $3)",
            )
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(kind)
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get("count")?)
        }

        pub async fn project_summaries(&self, user_id: Uuid) -> Result<Vec<ProjectSummary>, Error> {
            let rows = sqlx::query(
                "SELECT project_key, COUNT(*) AS count, \
                        MAX(created_at) AS latest_created_at \
                 FROM project_memories \
                 WHERE user_id = $1 \
                 GROUP BY project_key \
                 ORDER BY latest_created_at DESC, project_key ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| {
                    Ok(ProjectSummary {
                        project_key: r.try_get("project_key")?,
                        count: r.try_get("count")?,
                        latest_created_at: r.try_get("latest_created_at")?,
                    })
                })
                .collect()
        }

        pub async fn list_rows_capped(
            &self,
            user_id: Uuid,
            project_key: Option<&str>,
            cap: usize,
        ) -> Result<Vec<ProjectMemoryRow>, Error> {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {PROJECTION} \
                 FROM project_memories \
                 WHERE user_id = $1 AND ($2::text IS NULL OR project_key = $2) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT $3"
            )))
            .bind(user_id.to_string())
            .bind(project_key)
            .bind(cap as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_project_memory(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn decay_stale(
            &self,
            user_id: Uuid,
            factor: f64,
            floor: f64,
            cutoff: &str,
        ) -> Result<u64, Error> {
            // `GREATEST` is the postgres scalar-max; `MAX(a, b)` (the
            // sqlite spelling) is an aggregate there and would fail.
            let res = sqlx::query(
                "UPDATE project_memories SET confidence = GREATEST(confidence * $1, $2) \
                 WHERE user_id = $3 AND (last_used_at IS NULL OR last_used_at < $4)",
            )
            .bind(factor)
            .bind(floor)
            .bind(user_id.to_string())
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM project_memories WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }

    fn row_to_project_memory(r: &sqlx::postgres::PgRow) -> Result<ProjectMemoryRow, Error> {
        Ok(ProjectMemoryRow {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            project_key: r.try_get("project_key")?,
            kind: r.try_get("kind")?,
            origin: r.try_get("origin")?,
            content_nonce: r.try_get("content_nonce")?,
            content_ciphertext: r.try_get("content_ciphertext")?,
            confidence: r.try_get::<f32, _>("confidence")?,
            source_session_id: r.try_get("source_session_id")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            updated_at: r
                .try_get::<Option<String>, _>("updated_at")?
                .map(|s| parse_rfc3339(&s)),
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            expires_at: r
                .try_get::<Option<String>, _>("expires_at")?
                .map(|s| parse_rfc3339(&s)),
            revision: r.try_get("revision")?,
        })
    }

    fn row_to_project_meta(r: &sqlx::postgres::PgRow) -> Result<ProjectMemoryMeta, Error> {
        Ok(ProjectMemoryMeta {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            project_key: r.try_get("project_key")?,
            kind: r.try_get("kind")?,
            origin: r.try_get("origin")?,
            confidence: r.try_get::<f32, _>("confidence")?,
            source_session_id: r.try_get("source_session_id")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            updated_at: r
                .try_get::<Option<String>, _>("updated_at")?
                .map(|s| parse_rfc3339(&s)),
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            revision: r.try_get("revision")?,
        })
    }

    /// The `updated_at` / revision stamp: the SQLite `CURRENT_TIMESTAMP`
    /// shape (`YYYY-MM-DD HH:MM:SS`, so it stays lexicographically
    /// comparable with `created_at`) plus a fixed-width microsecond
    /// fraction, so two writes never share a revision token in
    /// practice. The revision is an opaque token — the precision only
    /// matters for uniqueness, never for display.
    fn now_stamp() -> String {
        let now = Utc::now();
        format!(
            "{}.{:06}",
            now.format("%Y-%m-%d %H:%M:%S"),
            now.timestamp_subsec_micros()
        )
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

    /// Tolerant timestamp parse — see the [`crate::memories`] copy.
    fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::{DateTime, NaiveDateTime, Utc};
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return dt.with_timezone(&Utc);
        }
        let mut normalized = s.replace(' ', "T");
        if let Some((head, sign, hours)) = split_bare_offset(&normalized) {
            normalized = format!("{head}{sign}{hours}:00");
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return dt.with_timezone(&Utc);
        }
        for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
                return naive.and_utc();
            }
        }
        Utc::now()
    }

    /// Split a trailing bare `±HH` offset off `s` — see the
    /// [`crate::memories`] copy.
    fn split_bare_offset(s: &str) -> Option<(String, char, String)> {
        if s.len() < 3 {
            return None;
        }
        let sign = match s.as_bytes()[s.len() - 3] {
            b'+' => '+',
            b'-' => '-',
            _ => return None,
        };
        let hours = &s[s.len() - 2..];
        if hours.len() != 2 || !hours.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((s[..s.len() - 3].to_string(), sign, hours.to_string()))
    }
}
