//! `chat_tool_events` repository.
//!
//! Per-session tool-call trace (migration `0032`). The tool loop
//! persists every dispatched tool result here so the chat UI can
//! re-render the full live flow after a reload, while the LLM only
//! ever receives `content_llm` (the summarized variant). Ownership
//! mirrors [`crate::chat_messages`]: rows are keyed on
//! `(user_id, session_id)` and the scoped view never takes a
//! `user_id` argument, so the `WHERE user_id = ?` filter cannot be
//! dropped by accident.
//!
//! ## Dual-backend
//!
//! Same `Inner { Sqlite, Postgres }` pattern as
//! [`crate::chat_messages`]; only the placeholder syntax differs.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, Clone)]
pub struct ToolEventRecord {
    pub id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub ordinal: i64,
    pub tool_call_id: String,
    pub name: String,
    pub ok: bool,
    /// Raw payload shown to the human; never placed in an LLM prompt.
    pub content_full: String,
    /// The (possibly summarized) content that entered the model context.
    pub content_llm: String,
    /// Wall-clock time spent inside `Agent::invoke`; `None` when the call
    /// never ran (denied, blocked, unknown tool).
    pub duration_ms: Option<i64>,
    /// N5 dropped-sibling marker (migration `0038`): `None` for a call
    /// that ran or was refused through the ordinary path, `"dropped"`
    /// for a sibling tool_call never dispatched because an earlier call
    /// in the same round paused for approval.
    pub decision: Option<String>,
    pub ts: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone)]
pub struct NewToolEvent {
    pub id: Uuid,
    pub tool_call_id: String,
    pub name: String,
    pub ok: bool,
    pub content_full: String,
    pub content_llm: String,
    pub duration_ms: Option<i64>,
    /// See [`ToolEventRecord::decision`].
    pub decision: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ToolEventError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}

impl From<Error> for ToolEventError {
    fn from(e: Error) -> Self {
        match e {
            Error::Database(inner) => ToolEventError::Sqlx(inner),
            other => ToolEventError::Sqlx(sqlx::Error::Protocol(other.to_string())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatToolEvents {
    inner: Inner,
}

#[derive(Clone, Debug)]
enum Inner {
    Sqlite(sqlite::SqliteChatToolEvents),
    Postgres(postgres::PgChatToolEvents),
}

impl ChatToolEvents {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self {
                inner: Inner::Sqlite(sqlite::SqliteChatToolEvents::new(p.clone())),
            },
            AnyPool::Postgres(p) => Self {
                inner: Inner::Postgres(postgres::PgChatToolEvents::new(p.clone())),
            },
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedChatToolEvents {
        ScopedChatToolEvents {
            inner: self.clone(),
            user_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedChatToolEvents {
    inner: ChatToolEvents,
    user_id: Uuid,
}

impl ScopedChatToolEvents {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn append(
        &self,
        session_id: Uuid,
        ev: NewToolEvent,
    ) -> Result<ToolEventRecord, ToolEventError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => s.append(self.user_id, session_id, ev).await,
            Inner::Postgres(p) => p.append(self.user_id, session_id, ev).await,
        }
    }

    pub async fn list(&self, session_id: Uuid) -> Result<Vec<ToolEventRecord>, ToolEventError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => s.list(self.user_id, session_id).await,
            Inner::Postgres(p) => p.list(self.user_id, session_id).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::chat_tool_events::{NewToolEvent, ToolEventError, ToolEventRecord};

    #[derive(Clone, Debug)]
    pub struct SqliteChatToolEvents {
        pub pool: SqlitePool,
    }

    impl SqliteChatToolEvents {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<ToolEventRecord>, ToolEventError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, ordinal, tool_call_id, name, ok, content_full, content_llm, duration_ms, decision, ts \
                 FROM chat_tool_events \
                 WHERE user_id = ?1 AND session_id = ?2 \
                 ORDER BY ordinal ASC",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn append(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            ev: NewToolEvent,
        ) -> Result<ToolEventRecord, ToolEventError> {
            let next_ordinal: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM chat_tool_events \
                 WHERE user_id = ?1 AND session_id = ?2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO chat_tool_events \
                 (id, session_id, user_id, ordinal, tool_call_id, name, ok, content_full, content_llm, duration_ms, decision, ts) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )
            .bind(ev.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(next_ordinal)
            .bind(&ev.tool_call_id)
            .bind(&ev.name)
            .bind(ev.ok)
            .bind(&ev.content_full)
            .bind(&ev.content_llm)
            .bind(ev.duration_ms)
            .bind(ev.decision.as_deref())
            .bind(now.to_rfc3339())
            .execute(&self.pool)
            .await?;
            Ok(ToolEventRecord {
                id: ev.id,
                session_id,
                user_id,
                ordinal: next_ordinal,
                tool_call_id: ev.tool_call_id,
                name: ev.name,
                ok: ev.ok,
                content_full: ev.content_full,
                content_llm: ev.content_llm,
                duration_ms: ev.duration_ms,
                decision: ev.decision,
                ts: now,
            })
        }
    }

    fn row_to_record(r: sqlx::sqlite::SqliteRow) -> Result<ToolEventRecord, ToolEventError> {
        let id: String = r.try_get("id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        let ts: String = r.try_get("ts")?;
        let ts = DateTime::parse_from_rfc3339(&ts)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        Ok(ToolEventRecord {
            id: Uuid::parse_str(&id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            ordinal: r.try_get("ordinal")?,
            tool_call_id: r.try_get("tool_call_id")?,
            name: r.try_get("name")?,
            ok: r.try_get("ok")?,
            content_full: r.try_get("content_full")?,
            content_llm: r.try_get("content_llm")?,
            duration_ms: r.try_get("duration_ms")?,
            decision: r.try_get("decision")?,
            ts,
        })
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::chat_tool_events::{NewToolEvent, ToolEventError, ToolEventRecord};

    #[derive(Clone, Debug)]
    pub struct PgChatToolEvents {
        pub pool: PgPool,
    }

    impl PgChatToolEvents {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<ToolEventRecord>, ToolEventError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, ordinal, tool_call_id, name, ok, content_full, content_llm, duration_ms, decision, ts \
                 FROM chat_tool_events \
                 WHERE user_id = $1 AND session_id = $2 \
                 ORDER BY ordinal ASC",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn append(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            ev: NewToolEvent,
        ) -> Result<ToolEventRecord, ToolEventError> {
            let next_ordinal: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM chat_tool_events \
                 WHERE user_id = $1 AND session_id = $2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO chat_tool_events \
                 (id, session_id, user_id, ordinal, tool_call_id, name, ok, content_full, content_llm, duration_ms, decision, ts) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
            .bind(ev.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(next_ordinal)
            .bind(&ev.tool_call_id)
            .bind(&ev.name)
            .bind(ev.ok)
            .bind(&ev.content_full)
            .bind(&ev.content_llm)
            .bind(ev.duration_ms)
            .bind(ev.decision.as_deref())
            .bind(now.to_rfc3339())
            .execute(&self.pool)
            .await?;
            Ok(ToolEventRecord {
                id: ev.id,
                session_id,
                user_id,
                ordinal: next_ordinal,
                tool_call_id: ev.tool_call_id,
                name: ev.name,
                ok: ev.ok,
                content_full: ev.content_full,
                content_llm: ev.content_llm,
                duration_ms: ev.duration_ms,
                decision: ev.decision,
                ts: now,
            })
        }
    }

    fn row_to_record(r: sqlx::postgres::PgRow) -> Result<ToolEventRecord, ToolEventError> {
        let id: String = r.try_get("id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        let ts: String = r.try_get("ts")?;
        let ts = DateTime::parse_from_rfc3339(&ts)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        Ok(ToolEventRecord {
            id: Uuid::parse_str(&id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            ordinal: r.try_get("ordinal")?,
            tool_call_id: r.try_get("tool_call_id")?,
            name: r.try_get("name")?,
            ok: r.try_get("ok")?,
            content_full: r.try_get("content_full")?,
            content_llm: r.try_get("content_llm")?,
            duration_ms: r.try_get("duration_ms")?,
            decision: r.try_get("decision")?,
            ts,
        })
    }
}
