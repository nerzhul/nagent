//! Per-user long-term memory repository
//!
//! Mirrors [`crate::credentials`]
//! in shape: an engine-agnostic [`Memories`] enum that owns the
//! per-engine SQL, a [`ScopedMemories`] view that drops the
//! `user_id` argument from its per-row methods, and
//! ciphertext-only row shapes — the encryption key lives in
//! `nagent-server` (`[auth.credentials].key`) and decryption happens
//! in the `MemorySource` adapter over there.
//!
//! The taxonomy columns (`subject`, `predicate`, `tags`) stay
//! plaintext so the recall query can stay a `WHERE … LIKE …` scan
//! without per-row decryption. The tradeoff (a subject/predicate leak
//! still leaks the shape of the user's facts) is deliberate, and a
//! blind-index PR is reserved for v2.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{MemoryMeta, MemoryRow, MemoryUpdateRequest, NewMemoryRequest};

/// Maximum number of rows the recall path is allowed to return.
/// Matches the `LIMIT 64` so a corrupt `value_ciphertext`
/// row cannot blow the per-chat memory budget by an unbounded
/// decrypt loop. The top-K for the auto-injected system block is a
/// smaller number (`[memory].recalled_top_k`, default 10) — the
/// repository still caps the decryption set at this number so a
/// future API caller cannot use a smaller `limit` to bypass it.
pub const RECALL_HARD_LIMIT: usize = 64;

/// Hard cap on one browser metadata page (migration 0050 X5). The
/// HTTP layer enforces its own smaller page size on top; this cap
/// only guards a pathological caller.
pub const META_PAGE_HARD_LIMIT: usize = 200;

/// Hard cap on the server-side search candidate set (migration 0050
/// X5). The browser search decrypts at most this many rows per query
/// (plan 1797586592010 §3.2 — bounded candidate decryption).
pub const SEARCH_CANDIDATE_HARD_LIMIT: usize = 256;

#[derive(Debug, Clone)]
pub enum Memories {
    Sqlite(sqlite::SqliteMemories),
    Postgres(postgres::PgMemories),
}

impl Memories {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteMemories::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgMemories::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`. The
    /// returned [`ScopedMemories`] drops the `user_id` argument on
    /// its per-row methods, so a route handler holding a scoped
    /// view cannot accidentally drop the `WHERE user_id = ?`
    /// filter.
    pub fn for_user(&self, user_id: Uuid) -> ScopedMemories {
        ScopedMemories {
            inner: self.clone(),
            user_id,
        }
    }

    /// Store one (already-encrypted) memory for `user_id`.
    ///
    /// Enforces the dedup-by-value contract:
    /// `(user_id, subject, predicate)` is treated as a logical
    /// triple and the row's `value_nonce` / `value_ciphertext` are
    /// replaced atomically when the same subject+predicate pair
    /// already exists for this user. The existing row's
    /// `confidence` is preserved unless the new request carries an
    /// explicit value, in which case the caller's value wins (so a
    /// store with `confidence = 1.0` keeps the row fresh, while a
    /// store that omits the field refreshes only the value).
    pub async fn upsert(&self, user_id: Uuid, req: NewMemoryRequest) -> Result<Uuid, Error> {
        match self {
            Memories::Sqlite(s) => s.upsert(user_id, req).await,
            Memories::Postgres(s) => s.upsert(user_id, req).await,
        }
    }

    /// Recall up to `limit` rows for `user_id`, optionally filtered
    /// by `subject`, `predicate`, and `tags` (each a case-
    /// insensitive `LIKE` pattern with `%` wildcards). The returned
    /// rows carry raw ciphertext — decryption is the caller's job
    /// (the `MemorySource` adapter in `nagent-server`).
    ///
    /// The recall query bumps `last_used_at` to the current
    /// timestamp on every row it surfaces; the bump
    /// happens in the same transaction so the audit / ranking stay
    /// consistent.
    pub async fn recall(
        &self,
        user_id: Uuid,
        subject: Option<&str>,
        predicate: Option<&str>,
        tags: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRow>, Error> {
        let bounded = limit.min(RECALL_HARD_LIMIT);
        match self {
            Memories::Sqlite(s) => s.recall(user_id, subject, predicate, tags, bounded).await,
            Memories::Postgres(s) => s.recall(user_id, subject, predicate, tags, bounded).await,
        }
    }

    /// List metadata for `user_id`, newest first. Powers
    /// `GET /api/memories` (the Settings-tab audit list) and the
    /// `memory_list` agent. Metadata-only — the row does NOT
    /// include the encrypted bytes.
    pub async fn list_meta(&self, user_id: Uuid, limit: usize) -> Result<Vec<MemoryMeta>, Error> {
        let bounded = limit.min(RECALL_HARD_LIMIT);
        match self {
            Memories::Sqlite(s) => s.list_meta(user_id, bounded).await,
            Memories::Postgres(s) => s.list_meta(user_id, bounded).await,
        }
    }

    /// Id-addressed full row (ciphertext included) for the browser
    /// detail path. `Ok(None)` for a foreign or missing id — the two
    /// are indistinguishable, so the route layer maps both to 404.
    pub async fn get_detail(&self, user_id: Uuid, id: Uuid) -> Result<Option<MemoryRow>, Error> {
        match self {
            Memories::Sqlite(s) => s.get_detail(user_id, id).await,
            Memories::Postgres(s) => s.get_detail(user_id, id).await,
        }
    }

    /// Metadata list with a bounded taxonomy search and deterministic
    /// pagination (migration 0050, X5 browser). `q` is a
    /// case-insensitive `LIKE %q%` over `subject` / `predicate` /
    /// `tags` (the plaintext taxonomy columns — the encrypted value
    /// is never scanned here; value search happens server-side over
    /// the [`list_rows_capped`] candidate set). Ordering is
    /// `created_at DESC, id DESC` so pagination is stable.
    pub async fn list_meta_page(
        &self,
        user_id: Uuid,
        q: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MemoryMeta>, Error> {
        let bounded = limit.min(META_PAGE_HARD_LIMIT);
        match self {
            Memories::Sqlite(s) => s.list_meta_page(user_id, q, bounded, offset).await,
            Memories::Postgres(s) => s.list_meta_page(user_id, q, bounded, offset).await,
        }
    }

    /// The number of metadata rows matching the same filter as
    /// [`list_meta_page`] — the browser pager's true total (the page
    /// length is NOT the total).
    pub async fn count_meta(&self, user_id: Uuid, q: Option<&str>) -> Result<i64, Error> {
        match self {
            Memories::Sqlite(s) => s.count_meta(user_id, q).await,
            Memories::Postgres(s) => s.count_meta(user_id, q).await,
        }
    }

    /// Bounded candidate set for the server-side value search: up to
    /// `cap` FULL rows (ciphertext included), newest first. The
    /// caller (the browser route) decrypts at most this many rows and
    /// BM25-ranks them — the plan's "bounded candidate decryption"
    /// contract.
    pub async fn list_rows_capped(
        &self,
        user_id: Uuid,
        cap: usize,
    ) -> Result<Vec<MemoryRow>, Error> {
        let bounded = cap.min(SEARCH_CANDIDATE_HARD_LIMIT);
        match self {
            Memories::Sqlite(s) => s.list_rows_capped(user_id, bounded).await,
            Memories::Postgres(s) => s.list_rows_capped(user_id, bounded).await,
        }
    }

    /// Edit one memory with an optimistic revision check (migration
    /// 0050). The update matches on
    /// `COALESCE(updated_at, created_at) = expected_revision`; a
    /// stale revision (or a foreign / missing id) affects zero rows
    /// and returns `Ok(None)` — the route layer maps that to 409 for
    /// a stale revision and 404 for a foreign id, which are
    /// indistinguishable at this layer. On success the row's
    /// `updated_at` is set and `Ok(Some(new_revision))` returns the
    /// fresh opaque token.
    pub async fn update(
        &self,
        user_id: Uuid,
        id: Uuid,
        req: MemoryUpdateRequest,
        expected_revision: &str,
    ) -> Result<Option<String>, Error> {
        match self {
            Memories::Sqlite(s) => s.update(user_id, id, req, expected_revision).await,
            Memories::Postgres(s) => s.update(user_id, id, req, expected_revision).await,
        }
    }

    /// Forget one memory by id. The cross-user attempt
    /// (forgetting another user's row) is refused with `Ok(0)` so
    /// a route handler cannot tell "exists but other user" from
    /// "does not exist" (matches the `Credentials` cross-user
    /// pattern).
    pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            Memories::Sqlite(s) => s.forget(user_id, id).await,
            Memories::Postgres(s) => s.forget(user_id, id).await,
        }
    }

    /// List up to `limit` FULL rows (ciphertext included) for
    /// `user_id`, oldest first — the PM3 consolidation scan.
    /// Unlike `recall` / `list_meta` this
    /// is NOT capped at [`RECALL_HARD_LIMIT`]: it serves a
    /// maintenance job whose batch size the caller configures
    /// (`[consolidation].max_memories_per_user`), and the rows carry
    /// raw ciphertext (decryption is the caller's job, with the
    /// caller's key).
    pub async fn list_all(&self, user_id: Uuid, limit: usize) -> Result<Vec<MemoryRow>, Error> {
        match self {
            Memories::Sqlite(s) => s.list_all(user_id, limit).await,
            Memories::Postgres(s) => s.list_all(user_id, limit).await,
        }
    }

    /// Decay the confidence of every STALE memory of `user_id`:
    /// rows whose `last_used_at` is older than `cutoff` (a UTC
    /// `YYYY-MM-DD HH:MM:SS` string — the same lexicographic-compare
    /// convention `schedules.next_run_at` uses — or `NULL`, never
    /// recalled). Each affected row's confidence becomes
    /// `max(confidence * factor, floor)`, so stale facts sink in the
    /// recall ranking without ever hitting zero. Returns the number
    /// of rows decayed. Powers the PM3 consolidation job.
    pub async fn decay_stale(
        &self,
        user_id: Uuid,
        factor: f64,
        floor: f64,
        cutoff: &str,
    ) -> Result<u64, Error> {
        match self {
            Memories::Sqlite(s) => s.decay_stale(user_id, factor, floor, cutoff).await,
            Memories::Postgres(s) => s.decay_stale(user_id, factor, floor, cutoff).await,
        }
    }

    /// Set one memory's confidence explicitly (PM3 demotion of a
    /// contradiction loser — non-destructive: the row stays, it just
    /// sinks in the recall ranking). Returns the rows updated (0 =
    /// absent or foreign-owned).
    pub async fn set_confidence(
        &self,
        user_id: Uuid,
        id: Uuid,
        confidence: f64,
    ) -> Result<u64, Error> {
        match self {
            Memories::Sqlite(s) => s.set_confidence(user_id, id, confidence).await,
            Memories::Postgres(s) => s.set_confidence(user_id, id, confidence).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedMemories {
    inner: Memories,
    user_id: Uuid,
}

impl ScopedMemories {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn upsert(&self, req: NewMemoryRequest) -> Result<Uuid, Error> {
        self.inner.upsert(self.user_id, req).await
    }

    pub async fn recall(
        &self,
        subject: Option<&str>,
        predicate: Option<&str>,
        tags: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MemoryRow>, Error> {
        self.inner
            .recall(self.user_id, subject, predicate, tags, limit)
            .await
    }

    pub async fn list_meta(&self, limit: usize) -> Result<Vec<MemoryMeta>, Error> {
        self.inner.list_meta(self.user_id, limit).await
    }

    pub async fn get_detail(&self, id: Uuid) -> Result<Option<MemoryRow>, Error> {
        self.inner.get_detail(self.user_id, id).await
    }

    pub async fn list_meta_page(
        &self,
        q: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<MemoryMeta>, Error> {
        self.inner
            .list_meta_page(self.user_id, q, limit, offset)
            .await
    }

    pub async fn count_meta(&self, q: Option<&str>) -> Result<i64, Error> {
        self.inner.count_meta(self.user_id, q).await
    }

    pub async fn list_rows_capped(&self, cap: usize) -> Result<Vec<MemoryRow>, Error> {
        self.inner.list_rows_capped(self.user_id, cap).await
    }

    pub async fn update(
        &self,
        id: Uuid,
        req: MemoryUpdateRequest,
        expected_revision: &str,
    ) -> Result<Option<String>, Error> {
        self.inner
            .update(self.user_id, id, req, expected_revision)
            .await
    }

    pub async fn forget(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.forget(self.user_id, id).await
    }

    pub async fn list_all(&self, limit: usize) -> Result<Vec<MemoryRow>, Error> {
        self.inner.list_all(self.user_id, limit).await
    }

    pub async fn decay_stale(&self, factor: f64, floor: f64, cutoff: &str) -> Result<u64, Error> {
        self.inner
            .decay_stale(self.user_id, factor, floor, cutoff)
            .await
    }

    pub async fn set_confidence(&self, id: Uuid, confidence: f64) -> Result<u64, Error> {
        self.inner
            .set_confidence(self.user_id, id, confidence)
            .await
    }
}

pub(crate) mod sqlite {
    use chrono::Utc;
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{MemoryMeta, MemoryRow, MemoryUpdateRequest, NewMemoryRequest};

    #[derive(Clone, Debug)]
    pub struct SqliteMemories {
        pub pool: SqlitePool,
    }

    impl SqliteMemories {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn upsert(&self, user_id: Uuid, req: NewMemoryRequest) -> Result<Uuid, Error> {
            let user_id_str = user_id.to_string();
            // Try INSERT. On the unique `(user_id, subject,
            // predicate)` collision we UPDATE in place to preserve
            // the row id (so callers that capture the returned id
            // before the call can still re-query by it).
            let new_id = Uuid::new_v4();
            let existing_id: Option<String> = sqlx::query(
                "SELECT id FROM memories \
                 WHERE user_id = ? AND subject = ? AND predicate = ?",
            )
            .bind(&user_id_str)
            .bind(&req.subject)
            .bind(&req.predicate)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| r.try_get::<String, _>("id"))
            .transpose()?;

            match existing_id {
                Some(id) => {
                    sqlx::query(
                        "UPDATE memories SET \
                            value_nonce = ?, value_ciphertext = ?, \
                            notes_nonce = ?, notes_ciphertext = ?, \
                            tags = ?, confidence = ?, \
                            source_session_id = ?, source_kind = ?, \
                            last_used_at = NULL \
                     WHERE id = ?",
                    )
                    .bind(&req.value_nonce)
                    .bind(&req.value_ciphertext)
                    .bind(req.notes_nonce.as_deref())
                    .bind(req.notes_ciphertext.as_deref())
                    .bind(&req.tags)
                    .bind(req.confidence)
                    .bind(req.source_session_id.as_deref())
                    .bind(&req.source_kind)
                    .bind(&id)
                    .execute(&self.pool)
                    .await?;
                    Ok(Uuid::parse_str(&id)?)
                }
                None => {
                    sqlx::query(
                        "INSERT INTO memories \
                            (id, user_id, subject, predicate, \
                             value_nonce, value_ciphertext, \
                             notes_nonce, notes_ciphertext, \
                             tags, confidence, \
                             source_session_id, source_kind) \
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(new_id.to_string())
                    .bind(&user_id_str)
                    .bind(&req.subject)
                    .bind(&req.predicate)
                    .bind(&req.value_nonce)
                    .bind(&req.value_ciphertext)
                    .bind(req.notes_nonce.as_deref())
                    .bind(req.notes_ciphertext.as_deref())
                    .bind(&req.tags)
                    .bind(req.confidence)
                    .bind(req.source_session_id.as_deref())
                    .bind(&req.source_kind)
                    .execute(&self.pool)
                    .await?;
                    Ok(new_id)
                }
            }
        }

        pub async fn recall(
            &self,
            user_id: Uuid,
            subject: Option<&str>,
            predicate: Option<&str>,
            tags: Option<&str>,
            limit: usize,
        ) -> Result<Vec<MemoryRow>, Error> {
            let user_id_str = user_id.to_string();
            // Escape `\`, `%`, `_` so a caller-supplied filter
            // cannot poison the `LIKE` pattern (defence in depth;
            // the agent-side JSON contract already constrains the
            // values, but the repository must not trust it).
            let subject_pat: Option<String> = subject.map(escape_like);
            let predicate_pat: Option<String> = predicate.map(escape_like);
            let tags_pat: Option<String> = tags.map(escape_like);
            let subj_ref = subject_pat.as_deref();
            let pred_ref = predicate_pat.as_deref();
            let tags_ref = tags_pat.as_deref();

            // SQLite lacks a boolean type — the LIKE match is
            // expressed as `(pat IS NULL OR col LIKE pat ESCAPE '\')`.
            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? \
                   AND (? IS NULL OR subject LIKE ? ESCAPE '\\') \
                   AND (? IS NULL OR predicate LIKE ? ESCAPE '\\') \
                   AND (? IS NULL OR tags LIKE ? ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT ?",
            )
            .bind(&user_id_str)
            .bind(subj_ref)
            .bind(subj_ref)
            .bind(pred_ref)
            .bind(pred_ref)
            .bind(tags_ref)
            .bind(tags_ref)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            // Bump `last_used_at` on the rows we just returned —
            // one UPDATE per id keeps the rank-bucket path correct
            // without holding a long-lived transaction.
            if !parsed.is_empty() {
                let ids: Vec<String> = parsed.iter().map(|r| r.id.to_string()).collect();
                let placeholders = std::iter::repeat_n("?", ids.len())
                    .collect::<Vec<_>>()
                    .join(",");
                let sql = format!(
                    "UPDATE memories SET last_used_at = CURRENT_TIMESTAMP \
                     WHERE user_id = ? AND id IN ({})",
                    placeholders
                );
                // sqlx 0.9 requires a `SqlSafeStr` query string; the
                // placeholder list is built above, so opt out of the
                // static-literal check explicitly.
                let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(&user_id_str);
                for id in &ids {
                    q = q.bind(id);
                }
                q.execute(&self.pool).await?;
            }
            Ok(parsed)
        }

        pub async fn list_meta(
            &self,
            user_id: Uuid,
            limit: usize,
        ) -> Result<Vec<MemoryMeta>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_memory_meta(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM memories WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }

        pub async fn list_all(&self, user_id: Uuid, limit: usize) -> Result<Vec<MemoryRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? \
                 ORDER BY created_at ASC, id ASC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_memory(&r)).collect()
        }

        pub async fn decay_stale(
            &self,
            user_id: Uuid,
            factor: f64,
            floor: f64,
            cutoff: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE memories SET confidence = MAX(confidence * ?, ?) \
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

        pub async fn set_confidence(
            &self,
            user_id: Uuid,
            id: Uuid,
            confidence: f64,
        ) -> Result<u64, Error> {
            let res =
                sqlx::query("UPDATE memories SET confidence = ? WHERE user_id = ? AND id = ?")
                    .bind(confidence)
                    .bind(user_id.to_string())
                    .bind(id.to_string())
                    .execute(&self.pool)
                    .await?;
            Ok(res.rows_affected())
        }

        pub async fn get_detail(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<MemoryRow>, Error> {
            let row = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_memory(&r)).transpose()
        }

        pub async fn list_meta_page(
            &self,
            user_id: Uuid,
            q: Option<&str>,
            limit: usize,
            offset: usize,
        ) -> Result<Vec<MemoryMeta>, Error> {
            let q_pat = q.map(escape_like).map(|p| format!("%{p}%"));
            let q_ref = q_pat.as_deref();
            let rows = sqlx::query(
                "SELECT id, subject, predicate, tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? \
                   AND (? IS NULL \
                        OR subject LIKE ? ESCAPE '\\' \
                        OR predicate LIKE ? ESCAPE '\\' \
                        OR tags LIKE ? ESCAPE '\\') \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ? OFFSET ?",
            )
            .bind(user_id.to_string())
            .bind(q_ref)
            .bind(q_ref)
            .bind(q_ref)
            .bind(q_ref)
            .bind(limit as i64)
            .bind(offset as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_memory_meta(&r)).collect()
        }

        pub async fn count_meta(&self, user_id: Uuid, q: Option<&str>) -> Result<i64, Error> {
            let q_pat = q.map(escape_like).map(|p| format!("%{p}%"));
            let q_ref = q_pat.as_deref();
            let row = sqlx::query(
                "SELECT COUNT(*) AS count \
                 FROM memories \
                 WHERE user_id = ? \
                   AND (? IS NULL \
                        OR subject LIKE ? ESCAPE '\\' \
                        OR predicate LIKE ? ESCAPE '\\' \
                        OR tags LIKE ? ESCAPE '\\')",
            )
            .bind(user_id.to_string())
            .bind(q_ref)
            .bind(q_ref)
            .bind(q_ref)
            .bind(q_ref)
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get("count")?)
        }

        pub async fn list_rows_capped(
            &self,
            user_id: Uuid,
            cap: usize,
        ) -> Result<Vec<MemoryRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = ? \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(cap as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_memory(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: MemoryUpdateRequest,
            expected_revision: &str,
        ) -> Result<Option<String>, Error> {
            let now = now_stamp();
            let row = sqlx::query(
                "UPDATE memories SET \
                     subject = ?, predicate = ?, tags = ?, \
                     value_nonce = ?, value_ciphertext = ?, \
                     notes_nonce = ?, notes_ciphertext = ?, \
                     confidence = ?, updated_at = ? \
                 WHERE user_id = ? AND id = ? \
                   AND COALESCE(updated_at, created_at) = ? \
                 RETURNING COALESCE(updated_at, created_at) AS revision",
            )
            .bind(&req.subject)
            .bind(&req.predicate)
            .bind(&req.tags)
            .bind(&req.value_nonce)
            .bind(&req.value_ciphertext)
            .bind(req.notes_nonce.as_deref())
            .bind(req.notes_ciphertext.as_deref())
            .bind(req.confidence as f64)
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
    }

    fn row_to_memory(r: &sqlx::sqlite::SqliteRow) -> Result<MemoryRow, Error> {
        Ok(MemoryRow {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            subject: r.try_get("subject")?,
            predicate: r.try_get("predicate")?,
            value_nonce: r.try_get("value_nonce")?,
            value_ciphertext: r.try_get("value_ciphertext")?,
            notes_nonce: r.try_get("notes_nonce")?,
            notes_ciphertext: r.try_get("notes_ciphertext")?,
            tags: r.try_get("tags")?,
            confidence: r.try_get::<f64, _>("confidence")? as f32,
            source_session_id: r.try_get("source_session_id")?,
            source_kind: r.try_get("source_kind")?,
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

    fn row_to_memory_meta(r: &sqlx::sqlite::SqliteRow) -> Result<MemoryMeta, Error> {
        Ok(MemoryMeta {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            subject: r.try_get("subject")?,
            predicate: r.try_get("predicate")?,
            tags: r.try_get("tags")?,
            confidence: r.try_get::<f64, _>("confidence")? as f32,
            source_session_id: r.try_get("source_session_id")?,
            source_kind: r.try_get("source_kind")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            revision: r.try_get("revision")?,
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            expires_at: r
                .try_get::<Option<String>, _>("expires_at")?
                .map(|s| parse_rfc3339(&s)),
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
        // Escape `\`, `%`, `_` so a caller-supplied LIKE pattern
        // cannot match more rows than asked for. The pair
        // (`ESCAPE '\'` in the SQL, `\` escapes here) is the SQLite
        // default.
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

    /// Tolerant timestamp parse: RFC 3339 (values bound by Rust
    /// code), the bare SQLite `CURRENT_TIMESTAMP` form
    /// (`YYYY-MM-DD HH:MM:SS`, no offset — every writer in this
    /// codebase stores UTC), and the Postgres text-cast form
    /// (`YYYY-MM-DD HH:MM:SS.ffffff+00`, possibly a bare `±HH`
    /// offset). Falls back to `now` only for values none of these
    /// match.
    fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
        use chrono::{DateTime, NaiveDateTime, Utc};
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return dt.with_timezone(&Utc);
        }
        // Postgres text-cast timestamps: space separator and possibly
        // a bare `±HH` offset (RFC 3339 requires 'T' and `±HH:MM`).
        let mut normalized = s.replace(' ', "T");
        if let Some((head, sign, hours)) = split_bare_offset(&normalized) {
            normalized = format!("{head}{sign}{hours}:00");
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return dt.with_timezone(&Utc);
        }
        // Naive forms (SQLite CURRENT_TIMESTAMP — stored UTC).
        for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
                return naive.and_utc();
            }
        }
        Utc::now()
    }

    /// Split a trailing bare `±HH` offset (the Postgres text cast
    /// emits `+00` without minutes) off `s`. Returns
    /// `(head, sign, hours)` when the last three characters are a
    /// sign + two digits, `None` otherwise.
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
    use crate::types::{MemoryMeta, MemoryRow, MemoryUpdateRequest, NewMemoryRequest};

    #[derive(Clone, Debug)]
    pub struct PgMemories {
        pub pool: PgPool,
    }

    impl PgMemories {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn upsert(&self, user_id: Uuid, req: NewMemoryRequest) -> Result<Uuid, Error> {
            // Postgres lacks `INSERT OR REPLACE`; emulate via
            // `WITH existing AS (SELECT …) UPDATE … RETURNING id
            // ELSE INSERT … RETURNING id` in a single statement so
            // the dedup + write stays atomic.
            let row = sqlx::query(
                "WITH existing AS ( \
                     SELECT id FROM memories \
                     WHERE user_id = $1 AND subject = $2 AND predicate = $3 \
                 ) \
                 UPDATE memories SET \
                     value_nonce = $4, value_ciphertext = $5, \
                     notes_nonce = $6, notes_ciphertext = $7, \
                     tags = $8, confidence = $9, \
                     source_session_id = $10, source_kind = $11, \
                     last_used_at = NULL \
                 WHERE id IN (SELECT id FROM existing) \
                 RETURNING id",
            )
            .bind(user_id.to_string())
            .bind(&req.subject)
            .bind(&req.predicate)
            .bind(&req.value_nonce)
            .bind(&req.value_ciphertext)
            .bind(req.notes_nonce.as_deref())
            .bind(req.notes_ciphertext.as_deref())
            .bind(&req.tags)
            .bind(req.confidence)
            .bind(req.source_session_id.as_deref())
            .bind(&req.source_kind)
            .fetch_optional(&self.pool)
            .await?;

            if let Some(r) = row {
                let id: String = r.try_get("id")?;
                return Ok(Uuid::parse_str(&id)?);
            }
            let new_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO memories \
                    (id, user_id, subject, predicate, \
                     value_nonce, value_ciphertext, \
                     notes_nonce, notes_ciphertext, \
                     tags, confidence, \
                     source_session_id, source_kind) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
            .bind(new_id.to_string())
            .bind(user_id.to_string())
            .bind(&req.subject)
            .bind(&req.predicate)
            .bind(&req.value_nonce)
            .bind(&req.value_ciphertext)
            .bind(req.notes_nonce.as_deref())
            .bind(req.notes_ciphertext.as_deref())
            .bind(&req.tags)
            .bind(req.confidence)
            .bind(req.source_session_id.as_deref())
            .bind(&req.source_kind)
            .execute(&self.pool)
            .await?;
            Ok(new_id)
        }

        pub async fn recall(
            &self,
            user_id: Uuid,
            subject: Option<&str>,
            predicate: Option<&str>,
            tags: Option<&str>,
            limit: usize,
        ) -> Result<Vec<MemoryRow>, Error> {
            let subject_pat = subject.map(escape_like);
            let predicate_pat = predicate.map(escape_like);
            let tags_pat = tags.map(escape_like);

            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL OR subject LIKE $2 ESCAPE '\\') \
                   AND ($3::text IS NULL OR predicate LIKE $3 ESCAPE '\\') \
                   AND ($4::text IS NULL OR tags LIKE $4 ESCAPE '\\') \
                 ORDER BY confidence DESC, last_used_at DESC NULLS LAST, created_at DESC \
                 LIMIT $5",
            )
            .bind(user_id.to_string())
            .bind(subject_pat.as_deref())
            .bind(predicate_pat.as_deref())
            .bind(tags_pat.as_deref())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;

            let parsed = rows
                .into_iter()
                .map(|r| row_to_memory(&r))
                .collect::<Result<Vec<_>, _>>()?;

            if !parsed.is_empty() {
                let ids: Vec<String> = parsed.iter().map(|r| r.id.to_string()).collect();
                sqlx::query(
                    "UPDATE memories SET last_used_at = $3 \
                     WHERE user_id = $1 AND id = ANY($2::text[])",
                )
                .bind(user_id.to_string())
                .bind(&ids)
                .bind(Utc::now().to_rfc3339())
                .execute(&self.pool)
                .await?;
            }
            Ok(parsed)
        }

        pub async fn list_meta(
            &self,
            user_id: Uuid,
            limit: usize,
        ) -> Result<Vec<MemoryMeta>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT $2",
            )
            .bind(user_id.to_string())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_memory_meta(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn forget(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM memories WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }

        pub async fn list_all(&self, user_id: Uuid, limit: usize) -> Result<Vec<MemoryRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 \
                 ORDER BY created_at ASC, id ASC \
                 LIMIT $2",
            )
            .bind(user_id.to_string())
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_memory(&r)).collect()
        }

        pub async fn decay_stale(
            &self,
            user_id: Uuid,
            factor: f64,
            floor: f64,
            cutoff: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE memories SET confidence = MAX(confidence * $1, $2) \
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

        pub async fn set_confidence(
            &self,
            user_id: Uuid,
            id: Uuid,
            confidence: f64,
        ) -> Result<u64, Error> {
            let res =
                sqlx::query("UPDATE memories SET confidence = $1 WHERE user_id = $2 AND id = $3")
                    .bind(confidence)
                    .bind(user_id.to_string())
                    .bind(id.to_string())
                    .execute(&self.pool)
                    .await?;
            Ok(res.rows_affected())
        }

        pub async fn get_detail(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<MemoryRow>, Error> {
            let row = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| row_to_memory(&r)).transpose()
        }

        pub async fn list_meta_page(
            &self,
            user_id: Uuid,
            q: Option<&str>,
            limit: usize,
            offset: usize,
        ) -> Result<Vec<MemoryMeta>, Error> {
            let q_pat = q.map(escape_like).map(|p| format!("%{p}%"));
            let rows = sqlx::query(
                "SELECT id, subject, predicate, tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL \
                        OR subject ILIKE $2 \
                        OR predicate ILIKE $2 \
                        OR tags ILIKE $2) \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT $3 OFFSET $4",
            )
            .bind(user_id.to_string())
            .bind(q_pat.as_deref())
            .bind(limit as i64)
            .bind(offset as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(|r| row_to_memory_meta(&r)).collect()
        }

        pub async fn count_meta(&self, user_id: Uuid, q: Option<&str>) -> Result<i64, Error> {
            let q_pat = q.map(escape_like).map(|p| format!("%{p}%"));
            let row = sqlx::query(
                "SELECT COUNT(*) AS count \
                 FROM memories \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL \
                        OR subject ILIKE $2 \
                        OR predicate ILIKE $2 \
                        OR tags ILIKE $2)",
            )
            .bind(user_id.to_string())
            .bind(q_pat.as_deref())
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get("count")?)
        }

        pub async fn list_rows_capped(
            &self,
            user_id: Uuid,
            cap: usize,
        ) -> Result<Vec<MemoryRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, subject, predicate, \
                        value_nonce, value_ciphertext, \
                        notes_nonce, notes_ciphertext, \
                        tags, confidence, \
                        source_session_id, source_kind, \
                        created_at, updated_at, last_used_at, expires_at, \
                        COALESCE(updated_at, created_at) AS revision \
                 FROM memories \
                 WHERE user_id = $1 \
                 ORDER BY created_at DESC, id DESC \
                 LIMIT $2",
            )
            .bind(user_id.to_string())
            .bind(cap as i64)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter()
                .map(|r| row_to_memory(&r))
                .collect::<Result<Vec<_>, _>>()
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: MemoryUpdateRequest,
            expected_revision: &str,
        ) -> Result<Option<String>, Error> {
            let now = now_stamp();
            let row = sqlx::query(
                "UPDATE memories SET \
                     subject = $1, predicate = $2, tags = $3, \
                     value_nonce = $4, value_ciphertext = $5, \
                     notes_nonce = $6, notes_ciphertext = $7, \
                     confidence = $8, updated_at = $9 \
                 WHERE user_id = $10 AND id = $11 \
                   AND COALESCE(updated_at, created_at) = $12 \
                 RETURNING COALESCE(updated_at, created_at) AS revision",
            )
            .bind(&req.subject)
            .bind(&req.predicate)
            .bind(&req.tags)
            .bind(&req.value_nonce)
            .bind(&req.value_ciphertext)
            .bind(req.notes_nonce.as_deref())
            .bind(req.notes_ciphertext.as_deref())
            .bind(req.confidence as f64)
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
    }

    fn row_to_memory(r: &sqlx::postgres::PgRow) -> Result<MemoryRow, Error> {
        Ok(MemoryRow {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            subject: r.try_get("subject")?,
            predicate: r.try_get("predicate")?,
            value_nonce: r.try_get("value_nonce")?,
            value_ciphertext: r.try_get("value_ciphertext")?,
            notes_nonce: r.try_get("notes_nonce")?,
            notes_ciphertext: r.try_get("notes_ciphertext")?,
            tags: r.try_get("tags")?,
            confidence: r.try_get::<f32, _>("confidence")?,
            source_session_id: r.try_get("source_session_id")?,
            source_kind: r.try_get("source_kind")?,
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

    fn row_to_memory_meta(r: &sqlx::postgres::PgRow) -> Result<MemoryMeta, Error> {
        Ok(MemoryMeta {
            id: Uuid::parse_str(r.try_get::<String, _>("id")?.as_str())?,
            subject: r.try_get("subject")?,
            predicate: r.try_get("predicate")?,
            tags: r.try_get("tags")?,
            confidence: r.try_get::<f32, _>("confidence")?,
            source_session_id: r.try_get("source_session_id")?,
            source_kind: r.try_get("source_kind")?,
            created_at: parse_rfc3339(&r.try_get::<String, _>("created_at")?),
            revision: r.try_get("revision")?,
            last_used_at: r
                .try_get::<Option<String>, _>("last_used_at")?
                .map(|s| parse_rfc3339(&s)),
            expires_at: r
                .try_get::<Option<String>, _>("expires_at")?
                .map(|s| parse_rfc3339(&s)),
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

    /// Tolerant timestamp parse — see the `sqlite` module's copy.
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

    /// Split a trailing bare `±HH` offset off `s` — see the `sqlite`
    /// module's copy.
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
