//! `chat_compactions` repository (consolidated plan §1.3, P0-1:
//! persisted / incremental context compaction, migration 0042).
//!
//! One active row per `(user_id, session_id)`: the latest compaction
//! summary + the `chat_messages.ordinal` of the last row it covers.
//! The server-side conversation rebuild (L7) starts from the summary
//! when a row exists — `chat_messages` itself keeps the full history
//! for the UI, so nothing is lost for the human reader.
//!
//! Ownership mirrors [`crate::chat_messages`]: every row is keyed on
//! `(user_id, session_id)` and the [`ScopedChatCompactions`] view
//! never takes a `user_id` argument, so the `WHERE user_id = ?`
//! filter cannot be dropped by accident. Session deletion cascades
//! through the FK (migration 0042).
//!
//! ## Dual-backend
//!
//! Same `Inner { Sqlite, Postgres }` pattern as
//! [`crate::chat_tool_events`]; only the placeholder syntax differs.
//! UUIDs bind as TEXT strings and timestamps are fixed-width RFC 3339
//! UTC (the [`crate::reminders`] binding rules).

use chrono::{DateTime, SecondsFormat, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, Clone)]
pub struct CompactionRecord {
    pub id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    /// The raw compaction summary text. The todo re-injection block
    /// is never part of it — it is appended wire-side on every
    /// compaction funnel, so a stale block cannot persist.
    pub summary: String,
    /// `chat_messages.ordinal` of the last row the summary covers.
    /// The rebuild replays `ordinal > covered_through` verbatim after
    /// the summary system message.
    pub covered_through: i64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewCompaction {
    pub id: Uuid,
    pub summary: String,
    pub covered_through: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum CompactionError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}

impl From<Error> for CompactionError {
    fn from(e: Error) -> Self {
        match e {
            Error::Database(inner) => CompactionError::Sqlx(inner),
            other => CompactionError::Sqlx(sqlx::Error::Protocol(other.to_string())),
        }
    }
}

/// Format a timestamp as the fixed-width RFC 3339 UTC string every
/// `chat_compactions` timestamp column stores (same rule as
/// [`crate::reminders`]).
fn fmt_ts(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[derive(Clone, Debug)]
pub struct ChatCompactions {
    inner: Inner,
}

#[derive(Clone, Debug)]
enum Inner {
    Sqlite(sqlite::SqliteChatCompactions),
    Postgres(postgres::PgChatCompactions),
}

impl ChatCompactions {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self {
                inner: Inner::Sqlite(sqlite::SqliteChatCompactions::new(p.clone())),
            },
            AnyPool::Postgres(p) => Self {
                inner: Inner::Postgres(postgres::PgChatCompactions::new(p.clone())),
            },
        }
    }

    /// Scope per-user operations to a single `user_id`. The returned
    /// [`ScopedChatCompactions`] does not take a `user_id` argument on
    /// its per-row methods, so a caller holding a scoped view cannot
    /// read or mutate another user's compaction.
    pub fn for_user(&self, user_id: Uuid) -> ScopedChatCompactions {
        ScopedChatCompactions {
            inner: self.clone(),
            user_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedChatCompactions {
    inner: ChatCompactions,
    user_id: Uuid,
}

impl ScopedChatCompactions {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// The session's active compaction, or `None` when it never
    /// compacted (the rebuild then replays the full history — exactly
    /// the pre-P0-1 behaviour).
    pub async fn get(&self, session_id: Uuid) -> Result<Option<CompactionRecord>, CompactionError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => s.get(self.user_id, session_id).await,
            Inner::Postgres(p) => p.get(self.user_id, session_id).await,
        }
    }

    /// Insert or replace the session's active compaction (the unique
    /// `(user_id, session_id)` index makes this a single-statement
    /// upsert on both engines). A new compaction supersedes the
    /// previous one: its summarizer input already carried the previous
    /// summary as context, so the newest summary subsumes it.
    pub async fn upsert(
        &self,
        session_id: Uuid,
        new: NewCompaction,
    ) -> Result<CompactionRecord, CompactionError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => s.upsert(self.user_id, session_id, new).await,
            Inner::Postgres(p) => p.upsert(self.user_id, session_id, new).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::Utc;
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::chat_compactions::{CompactionError, CompactionRecord, NewCompaction};

    use super::{fmt_ts, parse_ts};

    #[derive(Clone, Debug)]
    pub struct SqliteChatCompactions {
        pub pool: SqlitePool,
    }

    impl SqliteChatCompactions {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Option<CompactionRecord>, CompactionError> {
            let row = sqlx::query(
                "SELECT id, session_id, user_id, summary, covered_through, created_at \
                 FROM chat_compactions \
                 WHERE user_id = ?1 AND session_id = ?2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(row_to_record).transpose()
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            new: NewCompaction,
        ) -> Result<CompactionRecord, CompactionError> {
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO chat_compactions \
                 (id, session_id, user_id, summary, covered_through, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(user_id, session_id) DO UPDATE SET \
                 summary = excluded.summary, \
                 covered_through = excluded.covered_through, \
                 created_at = excluded.created_at",
            )
            .bind(new.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(&new.summary)
            .bind(new.covered_through)
            .bind(fmt_ts(now))
            .execute(&self.pool)
            .await?;
            self.get(user_id, session_id)
                .await?
                .ok_or(CompactionError::Sqlx(sqlx::Error::Protocol(
                    "chat_compactions upsert did not persist the row".into(),
                )))
        }
    }

    fn row_to_record(r: sqlx::sqlite::SqliteRow) -> Result<CompactionRecord, CompactionError> {
        let id: String = r.try_get("id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        let created_at: String = r.try_get("created_at")?;
        Ok(CompactionRecord {
            id: Uuid::parse_str(&id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            summary: r.try_get("summary")?,
            covered_through: r.try_get("covered_through")?,
            ts: parse_ts(&created_at),
        })
    }
}

pub(crate) mod postgres {
    use chrono::Utc;
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::chat_compactions::{CompactionError, CompactionRecord, NewCompaction};

    use super::{fmt_ts, parse_ts};

    #[derive(Clone, Debug)]
    pub struct PgChatCompactions {
        pub pool: PgPool,
    }

    impl PgChatCompactions {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Option<CompactionRecord>, CompactionError> {
            let row = sqlx::query(
                "SELECT id, session_id, user_id, summary, covered_through, created_at \
                 FROM chat_compactions \
                 WHERE user_id = $1 AND session_id = $2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(row_to_record).transpose()
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            new: NewCompaction,
        ) -> Result<CompactionRecord, CompactionError> {
            let row = sqlx::query(
                "INSERT INTO chat_compactions \
                 (id, session_id, user_id, summary, covered_through, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6) \
                 ON CONFLICT (user_id, session_id) DO UPDATE SET \
                 summary = excluded.summary, \
                 covered_through = excluded.covered_through, \
                 created_at = excluded.created_at \
                 RETURNING id, session_id, user_id, summary, covered_through, created_at",
            )
            .bind(new.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(&new.summary)
            .bind(new.covered_through)
            .bind(fmt_ts(Utc::now()))
            .fetch_one(&self.pool)
            .await?;
            row_to_record(row)
        }
    }

    fn row_to_record(r: sqlx::postgres::PgRow) -> Result<CompactionRecord, CompactionError> {
        let id: String = r.try_get("id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        let created_at: String = r.try_get("created_at")?;
        Ok(CompactionRecord {
            id: Uuid::parse_str(&id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            summary: r.try_get("summary")?,
            covered_through: r.try_get("covered_through")?,
            ts: parse_ts(&created_at),
        })
    }
}

#[cfg(test)]
mod tests {
    //! Smoke tests against an in-memory sqlite pool — the same shape
    //! the `chat_messages` tests use. The HTTP-level behaviour is
    //! covered by the server-side compaction tests.

    use super::*;

    async fn fresh() -> crate::Db {
        let opts = crate::DbOptions {
            backend: crate::DbEngine::Sqlite,
            url: "sqlite::memory:".into(),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = crate::Db::connect(&opts).await.expect("db connects");
        db.migrate().await.expect("migrations run");
        db
    }

    async fn seed_user(db: &crate::Db, user_id: Uuid) {
        let now = chrono::Utc::now().to_rfc3339();
        let params: [&str; 5] = [
            &user_id.to_string(),
            &format!("{user_id}@test.invalid"),
            "Test User",
            "test-only-hash",
            &now,
        ];
        db.raw_insert_one_str(
            "INSERT INTO users (id, email, display_name, provider, password_hash, created_at) \
             VALUES (?1, ?2, ?3, 'local', ?4, ?5)",
            &params,
        )
        .await
        .expect("users insert must succeed");
    }

    #[tokio::test]
    async fn upsert_then_get_round_trip() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let compactions = db.for_user(user).chat_compactions();

        assert!(compactions.get(session).await.unwrap().is_none());

        let rec = compactions
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "first summary".into(),
                    covered_through: 4,
                },
            )
            .await
            .unwrap();
        assert_eq!(rec.summary, "first summary");
        assert_eq!(rec.covered_through, 4);

        let got = compactions.get(session).await.unwrap().expect("row");
        assert_eq!(got.id, rec.id);
        assert_eq!(got.summary, "first summary");
        assert_eq!(got.covered_through, 4);
    }

    #[tokio::test]
    async fn second_upsert_supersedes_the_first() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let compactions = db.for_user(user).chat_compactions();

        compactions
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "v1".into(),
                    covered_through: 2,
                },
            )
            .await
            .unwrap();
        let v2 = compactions
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "v2".into(),
                    covered_through: 9,
                },
            )
            .await
            .unwrap();
        let got = compactions.get(session).await.unwrap().expect("row");
        assert_eq!(got.summary, "v2");
        assert_eq!(got.covered_through, 9);
        // Still exactly one row for the session (unique index).
        assert_eq!(v2.session_id, session);
    }

    #[tokio::test]
    async fn scoped_view_cannot_reach_another_users_compaction() {
        let db = fresh().await;
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, alice).await;
        seed_user(&db, bob).await;
        db.admin().chat_sessions.bind(session, alice).await.unwrap();
        db.for_user(alice)
            .chat_compactions()
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "alice's context".into(),
                    covered_through: 3,
                },
            )
            .await
            .unwrap();
        assert!(
            db.for_user(bob)
                .chat_compactions()
                .get(session)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn session_delete_cascades() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        db.for_user(user)
            .chat_compactions()
            .upsert(
                session,
                NewCompaction {
                    id: Uuid::new_v4(),
                    summary: "doomed".into(),
                    covered_through: 1,
                },
            )
            .await
            .unwrap();
        db.admin()
            .chat_sessions
            .delete(session, user)
            .await
            .unwrap();
        assert!(
            db.for_user(user)
                .chat_compactions()
                .get(session)
                .await
                .unwrap()
                .is_none()
        );
    }
}
