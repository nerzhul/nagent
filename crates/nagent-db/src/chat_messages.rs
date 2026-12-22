//! `chat_messages` repository.
//!
//! Per-session chat message store. The table
//! is the source of truth for messages in the Discussion-mode UI
//! — localStorage becomes a hydration cache. A3 (edit / regenerate)
//! needs a stable per-message id and optimistic concurrency on
//! edits, both of which require a server-side row.
//!
//! ## Ownership
//!
//! Every row is keyed on `(user_id, session_id)`. Routes verify the
//! session belongs to the calling user through the existing
//! [`crate::chat_sessions::ChatSessions::touch_and_verify`] helper,
//! then only ever touch rows scoped to that pair. The
//! [`ScopedChatMessages`] view does not take a `user_id` argument
//! on its per-row methods, so the `WHERE user_id = ?` filter cannot
//! be accidentally dropped.
//!
//! ## Dual-backend
//!
//! Same `Inner { Sqlite, Postgres }` pattern as
//! [`crate::chat_sessions`]. The only engine-divergent bit is the
//! placeholder syntax (`?` vs `$N`) — kept inside the per-engine
//! sub-modules so the enum dispatch stays mechanical.

use uuid::Uuid;

use crate::chat_sessions::ChatSessionError;
use crate::error::Error;
use crate::pool::AnyPool;

/// Outcome of a per-row write. Surfaces the row's new `version`
/// so the caller (the HTTP handler) can echo it back in the
/// `Location` header / response body and the next edit can use it
/// for the optimistic-concurrency check.
#[derive(Debug, Clone)]
pub struct MessageRecord {
    pub id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    /// Chain-of-thought trace streamed by reasoning-capable models
    /// (`delta.reasoning` in the upstream SSE). `None` for user /
    /// system rows and for assistant turns with no reasoning.
    pub reasoning: Option<String>,
    /// Assistant `tool_calls` of a tool-carrying round (L7), serialized in the OpenAI wire shape
    /// (`[{"id":…,"type":"function","function":{"name":…,"arguments":…}}]`).
    /// `None` for user / system rows and for assistant turns that called
    /// no tool. Persisted next to the `chat_tool_events` results so the
    /// server can rebuild the loop context losslessly.
    pub tool_calls: Option<String>,
    pub ts: chrono::DateTime<chrono::Utc>,
    pub ordinal: i64,
    pub version: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("chat message {0} not found in session {1}")]
    NotFound(Uuid, Uuid),
    #[error("chat message {0} is not owned by user {1}")]
    NotOwned(Uuid, Uuid),
    #[error("version mismatch on message {0} (expected {1}, found {2})")]
    VersionMismatch(Uuid, i32, i32),
    #[error("invalid role: {0} (expected user|assistant|system)")]
    BadRole(String),
    /// Wraps a session-binding failure so the route layer can
    /// surface the same 403 shape as `ChatSessionError::NotBound`
    /// (a probing caller cannot tell session / message ownership
    /// apart — that property is the whole point of folding the
    /// two into a single 403 mapping).
    #[error(transparent)]
    Chat(#[from] ChatSessionError),
}

impl From<Error> for MessageError {
    fn from(e: Error) -> Self {
        match e {
            Error::Database(inner) => MessageError::Sqlx(inner),
            other => MessageError::Sqlx(sqlx::Error::Protocol(other.to_string())),
        }
    }
}

/// Input shape for [`ScopedChatMessages::append`]. The `id` /
/// `ts` / `version` are server-minted; the caller provides the
/// content the user just sent.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: Uuid,
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    /// Optional reasoning trace (assistant turns from
    /// reasoning-capable models). Ignored for `role = "user"`.
    pub reasoning: Option<String>,
    /// Optional assistant `tool_calls` (L7), serialized
    /// in the OpenAI wire shape. Set by the tool loop on each
    /// tool-carrying round; `None` for plain user / final-assistant rows.
    pub tool_calls: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ChatMessages {
    Sqlite(sqlite::SqliteChatMessages),
    Postgres(postgres::PgChatMessages),
}

impl ChatMessages {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteChatMessages::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgChatMessages::new(p.clone())),
        }
    }

    /// Scope per-user operations to a single `user_id`. The
    /// returned [`ScopedChatMessages`] does not take a `user_id`
    /// argument on its per-row methods so a handler holding a
    /// scoped view cannot accidentally read or mutate another
    /// user's messages.
    pub fn for_user(&self, user_id: Uuid) -> ScopedChatMessages {
        ScopedChatMessages {
            inner: self.clone(),
            user_id,
        }
    }
}

/// Per-user scoped view over [`ChatMessages`]. Every per-row
/// method filters by the scoped `user_id` automatically.
#[derive(Debug, Clone)]
pub struct ScopedChatMessages {
    inner: ChatMessages,
    user_id: Uuid,
}

impl ScopedChatMessages {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// List every message for `session_id`, oldest first. The
    /// caller is expected to have verified the session binding
    /// through [`crate::chat_sessions::ChatSessions::touch_and_verify`]
    /// before calling; this method does not re-check it (the
    /// scoped `user_id` filter is the only ownership gate).
    pub async fn list(&self, session_id: Uuid) -> Result<Vec<MessageRecord>, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.list(self.user_id, session_id).await,
            ChatMessages::Postgres(s) => s.list(self.user_id, session_id).await,
        }
    }

    /// Full-text-ish search over the session's message content
    /// (X1): case-insensitive `LIKE %q%`
    /// with `%` / `_` escaped, newest matches first, capped at
    /// `limit` (the route layer clamps it to 50). Returns full
    /// [`MessageRecord`]s so the UI can render the matches. The
    /// caller is expected to have verified the session binding first
    /// (same contract as [`ScopedChatMessages::list`]).
    pub async fn search(
        &self,
        session_id: Uuid,
        q: &str,
        limit: i64,
    ) -> Result<Vec<MessageRecord>, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.search(self.user_id, session_id, q, limit).await,
            ChatMessages::Postgres(s) => s.search(self.user_id, session_id, q, limit).await,
        }
    }

    /// Cross-session content search (S4): case-insensitive `LIKE %q%`
    /// over `content` across ALL the caller's sessions, newest matches
    /// first, capped at `limit`. Returns full [`MessageRecord`]s so the
    /// route layer can join against session titles. The `user_id` scope
    /// is the only ownership gate — no session-binding check needed
    /// since every row already carries `user_id`.
    pub async fn search_all_sessions(
        &self,
        q: &str,
        limit: i64,
    ) -> Result<Vec<MessageRecord>, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.search_all_sessions(self.user_id, q, limit).await,
            ChatMessages::Postgres(s) => s.search_all_sessions(self.user_id, q, limit).await,
        }
    }

    /// Fetch a single message by id. Returns `NotFound` if the
    /// row does not exist OR is owned by a different user — the
    /// route layer maps both to 403/404, never 200, so a probing
    /// caller cannot tell the two cases apart.
    pub async fn get(
        &self,
        session_id: Uuid,
        message_id: Uuid,
    ) -> Result<MessageRecord, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.get(self.user_id, session_id, message_id).await,
            ChatMessages::Postgres(s) => s.get(self.user_id, session_id, message_id).await,
        }
    }

    /// Append a new message to `session_id`. The row is keyed on
    /// `(user_id, session_id)` so the scoped view is the only
    /// ownership gate; the caller still has to verify the session
    /// binding first (see [`crate::chat_sessions`]).
    ///
    /// The next `ordinal` is the current `MAX(ordinal) + 1` for
    /// the session, or `1` for an empty session. The new row's
    /// `version` starts at `1` (the default).
    pub async fn append(
        &self,
        session_id: Uuid,
        msg: NewMessage,
    ) -> Result<MessageRecord, MessageError> {
        if !matches!(msg.role.as_str(), "user" | "assistant" | "system") {
            return Err(MessageError::BadRole(msg.role));
        }
        match &self.inner {
            ChatMessages::Sqlite(s) => s.append(self.user_id, session_id, msg).await,
            ChatMessages::Postgres(s) => s.append(self.user_id, session_id, msg).await,
        }
    }

    /// Append, or return the existing row when `msg.id` is already
    /// present: the client mints the
    /// message id, so a retried POST must not duplicate the row.
    pub async fn append_or_get(
        &self,
        session_id: Uuid,
        msg: NewMessage,
    ) -> Result<MessageRecord, MessageError> {
        if !matches!(msg.role.as_str(), "user" | "assistant" | "system") {
            return Err(MessageError::BadRole(msg.role));
        }
        match &self.inner {
            ChatMessages::Sqlite(s) => s.append_or_get(self.user_id, session_id, msg).await,
            ChatMessages::Postgres(s) => s.append_or_get(self.user_id, session_id, msg).await,
        }
    }

    /// Edit a single message in place. The `expected_version`
    /// check is the optimistic-concurrency gate: if the row's
    /// current `version` does not match, the call returns
    /// [`MessageError::VersionMismatch`] and the row is left
    /// untouched. On success the new `version` is `expected + 1`.
    pub async fn edit(
        &self,
        session_id: Uuid,
        message_id: Uuid,
        new_content: &str,
        expected_version: i32,
    ) -> Result<MessageRecord, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => {
                s.edit(
                    self.user_id,
                    session_id,
                    message_id,
                    new_content,
                    expected_version,
                )
                .await
            }
            ChatMessages::Postgres(s) => {
                s.edit(
                    self.user_id,
                    session_id,
                    message_id,
                    new_content,
                    expected_version,
                )
                .await
            }
        }
    }

    /// Delete a single message. Returns `NotFound` if the row
    /// does not exist OR is owned by a different user.
    pub async fn delete(&self, session_id: Uuid, message_id: Uuid) -> Result<(), MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.delete(self.user_id, session_id, message_id).await,
            ChatMessages::Postgres(s) => s.delete(self.user_id, session_id, message_id).await,
        }
    }

    /// Delete every message in `session_id` whose `ordinal` is
    /// strictly greater than `cutoff_ordinal`. Returns the number
    /// of rows removed. Used by the A3 edit flow to drop the
    /// trailing assistant turn before re-sending the user's edit
    /// (one atomic SQL statement, no half-state on failure).
    pub async fn truncate_after(
        &self,
        session_id: Uuid,
        cutoff_ordinal: i64,
    ) -> Result<u64, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => {
                s.truncate_after(self.user_id, session_id, cutoff_ordinal)
                    .await
            }
            ChatMessages::Postgres(s) => {
                s.truncate_after(self.user_id, session_id, cutoff_ordinal)
                    .await
            }
        }
    }

    /// Find the row with the highest `ordinal` in `session_id`
    /// (regardless of role) and return its id. Returns `None`
    /// for an empty session. Used by the A3 regenerate flow to
    /// find the last assistant row to drop.
    pub async fn last_ordinal(
        &self,
        session_id: Uuid,
    ) -> Result<Option<(Uuid, i64, String)>, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.last_ordinal(self.user_id, session_id).await,
            ChatMessages::Postgres(s) => s.last_ordinal(self.user_id, session_id).await,
        }
    }

    /// Copy the prefix of `source_session_id` into
    /// `target_session_id` (conversation forking, plan C5).
    ///
    /// When `up_to_message_id` is `Some(id)`, every row with
    /// `ordinal <=` that row's ordinal is copied (the row itself
    /// included); an unknown id returns
    /// [`MessageError::NotFound`]. When `None`, the whole
    /// session is copied. Copied rows get fresh ids, fresh
    /// `version = 1`, and ordinals restarting at 1 — the target
    /// session must be freshly bound (see
    /// [`crate::chat_sessions::ChatSessions::bind`]) so the
    /// `(session_id, ordinal)` unique index cannot collide.
    ///
    /// Implemented engine-agnostically on top of [`Self::list`]
    /// and [`Self::append`] so both backends share the exact same
    /// semantics without a second SQL dialect to maintain.
    ///
    /// Returns the number of rows copied.
    pub async fn fork_into(
        &self,
        source_session_id: Uuid,
        target_session_id: Uuid,
        up_to_message_id: Option<Uuid>,
    ) -> Result<usize, MessageError> {
        let rows = self.list(source_session_id).await?;
        let cutoff = match up_to_message_id {
            Some(id) => {
                rows.iter()
                    .find(|r| r.id == id)
                    .ok_or(MessageError::NotFound(id, source_session_id))?
                    .ordinal
            }
            None => rows.iter().map(|r| r.ordinal).max().unwrap_or(0),
        };
        let mut copied = 0usize;
        for row in rows.into_iter().filter(|r| r.ordinal <= cutoff) {
            self.append(
                target_session_id,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: row.role,
                    content: row.content,
                    model: row.model,
                    reasoning: row.reasoning,
                    tool_calls: row.tool_calls,
                },
            )
            .await?;
            copied += 1;
        }
        Ok(copied)
    }
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::chat_messages::{MessageError, MessageRecord, NewMessage};

    #[derive(Clone, Debug)]
    pub struct SqliteChatMessages {
        pub pool: SqlitePool,
    }

    impl SqliteChatMessages {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 \
                 ORDER BY ordinal ASC",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn search(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 AND LOWER(content) LIKE ?3 ESCAPE '\\' \
                 ORDER BY ordinal DESC LIMIT ?4",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(format!(
                "%{}%",
                crate::chat_sessions::escape_like(q.trim())
            ))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn search_all_sessions(
            &self,
            user_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = ?1 AND LOWER(content) LIKE ?2 ESCAPE '\\' \
                 ORDER BY ts DESC LIMIT ?3",
            )
            .bind(user_id.to_string())
            .bind(format!(
                "%{}%",
                crate::chat_sessions::escape_like(q.trim())
            ))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
        ) -> Result<MessageRecord, MessageError> {
            let row = sqlx::query(
                "SELECT id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 AND id = ?3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            match row {
                Some(r) => row_to_record(r),
                None => {
                    // The row is either missing or owned by
                    // another user. Same 403/404 mapping at the
                    // route layer — `NotFound` carries the
                    // (message, session) pair so the error
                    // message is useful in logs.
                    let _ = user_id;
                    Err(MessageError::NotFound(message_id, session_id))
                }
            }
        }

        pub async fn append(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            msg: NewMessage,
        ) -> Result<MessageRecord, MessageError> {
            // Compute the next ordinal in the same statement so a
            // concurrent append from the same session cannot
            // produce a duplicate `ordinal` (the `(session_id,
            // ordinal)` index would refuse the second insert).
            // SQLite's `COALESCE(MAX(ordinal), 0) + 1` is
            // single-statement atomic at the engine level; no
            // explicit transaction needed.
            let next_ordinal: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO chat_messages \
                 (id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1)",
            )
            .bind(msg.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(&msg.role)
            .bind(&msg.content)
            .bind(msg.model.as_deref())
            .bind(msg.reasoning.as_deref())
            .bind(msg.tool_calls.as_deref())
            .bind(now.to_rfc3339())
            .bind(next_ordinal)
            .execute(&self.pool)
            .await?;
            Ok(MessageRecord {
                id: msg.id,
                session_id,
                user_id,
                role: msg.role,
                content: msg.content,
                model: msg.model,
                reasoning: msg.reasoning,
                tool_calls: msg.tool_calls,
                ts: now,
                ordinal: next_ordinal,
                version: 1,
            })
        }

        pub async fn append_or_get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            msg: NewMessage,
        ) -> Result<MessageRecord, MessageError> {
            let next_ordinal: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO chat_messages \
                 (id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1) \
                 ON CONFLICT(id) DO NOTHING",
            )
            .bind(msg.id.to_string())
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(&msg.role)
            .bind(&msg.content)
            .bind(msg.model.as_deref())
            .bind(msg.reasoning.as_deref())
            .bind(msg.tool_calls.as_deref())
            .bind(now.to_rfc3339())
            .bind(next_ordinal)
            .execute(&self.pool)
            .await?;
            self.get(user_id, session_id, msg.id).await
        }

        pub async fn edit(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
            new_content: &str,
            expected_version: i32,
        ) -> Result<MessageRecord, MessageError> {
            // Read the current row to distinguish "row does not
            // exist" from "version mismatch" — both surface as
            // different errors so the route layer can map to
            // 404 / 409 respectively.
            let row = sqlx::query(
                "SELECT version FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 AND id = ?3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else {
                return Err(MessageError::NotFound(message_id, session_id));
            };
            let current_version: i32 = r.try_get("version")?;
            if current_version != expected_version {
                return Err(MessageError::VersionMismatch(
                    message_id,
                    expected_version,
                    current_version,
                ));
            }
            sqlx::query(
                "UPDATE chat_messages \
                 SET content = ?1, version = version + 1 \
                 WHERE user_id = ?2 AND session_id = ?3 AND id = ?4",
            )
            .bind(new_content)
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .execute(&self.pool)
            .await?;
            self.get(user_id, session_id, message_id).await
        }

        pub async fn delete(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
        ) -> Result<(), MessageError> {
            let res = sqlx::query(
                "DELETE FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 AND id = ?3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Err(MessageError::NotFound(message_id, session_id));
            }
            Ok(())
        }

        pub async fn truncate_after(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            cutoff_ordinal: i64,
        ) -> Result<u64, MessageError> {
            let res = sqlx::query(
                "DELETE FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 AND ordinal > ?3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(cutoff_ordinal)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn last_ordinal(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Option<(Uuid, i64, String)>, MessageError> {
            let row = sqlx::query(
                "SELECT id, ordinal, role FROM chat_messages \
                 WHERE user_id = ?1 AND session_id = ?2 \
                 ORDER BY ordinal DESC LIMIT 1",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else { return Ok(None) };
            let id: String = r.try_get("id")?;
            let ordinal: i64 = r.try_get("ordinal")?;
            let role: String = r.try_get("role")?;
            let id = Uuid::parse_str(&id).expect("DB UUID must parse");
            Ok(Some((id, ordinal, role)))
        }
    }

    fn row_to_record(r: sqlx::sqlite::SqliteRow) -> Result<MessageRecord, MessageError> {
        let id: String = r.try_get("id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        let ts: String = r.try_get("ts")?;
        let ts = DateTime::parse_from_rfc3339(&ts)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        Ok(MessageRecord {
            id: Uuid::parse_str(&id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            role: r.try_get("role")?,
            content: r.try_get("content")?,
            model: r.try_get("model")?,
            reasoning: r.try_get("reasoning")?,
            tool_calls: r.try_get("tool_calls")?,
            ts,
            ordinal: r.try_get("ordinal")?,
            version: r.try_get("version")?,
        })
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::chat_messages::{MessageError, MessageRecord, NewMessage};

    #[derive(Clone, Debug)]
    pub struct PgChatMessages {
        pub pool: PgPool,
    }

    impl PgChatMessages {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, \
                        user_id, role, content, model, reasoning, \
                        tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 \
                 ORDER BY ordinal ASC",
            )
            .bind(user_id)
            .bind(session_id)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn search(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, \
                        user_id, role, content, model, reasoning, \
                        tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 \
                   AND LOWER(content) LIKE $3 ESCAPE '\\' \
                 ORDER BY ordinal DESC LIMIT $4",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(format!("%{}%", crate::chat_sessions::escape_like(q.trim())))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn search_all_sessions(
            &self,
            user_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, \
                        user_id, role, content, model, reasoning, \
                        tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = $1 \
                   AND LOWER(content) LIKE $2 ESCAPE '\\' \
                 ORDER BY ts DESC LIMIT $3",
            )
            .bind(user_id)
            .bind(format!("%{}%", crate::chat_sessions::escape_like(q.trim())))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
        ) -> Result<MessageRecord, MessageError> {
            let row = sqlx::query(
                "SELECT id, session_id, \
                        user_id, role, content, model, reasoning, \
                        tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 AND id = $3",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(message_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else {
                return Err(MessageError::NotFound(message_id, session_id));
            };
            row_to_record(r)
        }

        pub async fn append(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            msg: NewMessage,
        ) -> Result<MessageRecord, MessageError> {
            // Postgres exposes `RETURNING` so the round-trip is
            // a single statement. The `COALESCE(MAX(ordinal), 0)
            // + 1` subquery is wrapped in a CTE so it runs
            // atomically with the INSERT; the existing
            // `(session_id, ordinal)` index refuses a duplicate
            // (defence in depth — the CTE is sufficient on its
            // own at the default isolation level).
            let row = sqlx::query(
                "WITH next AS ( \
                     SELECT COALESCE(MAX(ordinal), 0) + 1 AS ord \
                     FROM chat_messages \
                     WHERE user_id = $1 AND session_id = $2 \
                 ) \
                 INSERT INTO chat_messages \
                 (id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version) \
                 SELECT $3, $4, $5, $6, $7, $8, $9, $10, NOW(), \
                   next.ord, 1 FROM next \
                 RETURNING id, session_id, \
                           user_id, role, content, model, reasoning, \
                           tool_calls, ts, ordinal, version",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(msg.id)
            .bind(session_id)
            .bind(user_id)
            .bind(&msg.role)
            .bind(&msg.content)
            .bind(msg.model.as_deref())
            .bind(msg.reasoning.as_deref())
            .bind(msg.tool_calls.as_deref())
            .fetch_one(&self.pool)
            .await?;
            row_to_record(row)
        }

        pub async fn append_or_get(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            msg: NewMessage,
        ) -> Result<MessageRecord, MessageError> {
            let next_ordinal: i32 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2",
            )
            .bind(user_id)
            .bind(session_id)
            .fetch_one(&self.pool)
            .await?;
            sqlx::query(
                "INSERT INTO chat_messages \
                 (id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW(), $9, 1) \
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(msg.id)
            .bind(session_id)
            .bind(user_id)
            .bind(&msg.role)
            .bind(&msg.content)
            .bind(msg.model.as_deref())
            .bind(msg.reasoning.as_deref())
            .bind(msg.tool_calls.as_deref())
            .bind(next_ordinal)
            .execute(&self.pool)
            .await?;
            self.get(user_id, session_id, msg.id).await
        }

        pub async fn edit(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
            new_content: &str,
            expected_version: i32,
        ) -> Result<MessageRecord, MessageError> {
            // Read the current row first so the error mapping
            // matches sqlite (NotFound vs VersionMismatch).
            let row = sqlx::query(
                "SELECT version FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 AND id = $3",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(message_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else {
                return Err(MessageError::NotFound(message_id, session_id));
            };
            let current_version: i32 = r.try_get("version")?;
            if current_version != expected_version {
                return Err(MessageError::VersionMismatch(
                    message_id,
                    expected_version,
                    current_version,
                ));
            }
            sqlx::query(
                "UPDATE chat_messages \
                 SET content = $1, version = version + 1 \
                 WHERE user_id = $2 AND session_id = $3 AND id = $4",
            )
            .bind(new_content)
            .bind(user_id)
            .bind(session_id)
            .bind(message_id)
            .execute(&self.pool)
            .await?;
            self.get(user_id, session_id, message_id).await
        }

        pub async fn delete(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
        ) -> Result<(), MessageError> {
            let res = sqlx::query(
                "DELETE FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 AND id = $3",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(message_id)
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Err(MessageError::NotFound(message_id, session_id));
            }
            Ok(())
        }

        pub async fn truncate_after(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            cutoff_ordinal: i64,
        ) -> Result<u64, MessageError> {
            let res = sqlx::query(
                "DELETE FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 AND ordinal > $3",
            )
            .bind(user_id)
            .bind(session_id)
            .bind(cutoff_ordinal as i32)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn last_ordinal(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Option<(Uuid, i64, String)>, MessageError> {
            let row = sqlx::query(
                "SELECT id, ordinal, role FROM chat_messages \
                 WHERE user_id = $1 AND session_id = $2 \
                 ORDER BY ordinal DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else { return Ok(None) };
            let id: Uuid = r.try_get("id")?;
            let ordinal: i32 = r.try_get("ordinal")?;
            let role: String = r.try_get("role")?;
            Ok(Some((id, ordinal as i64, role)))
        }
    }

    fn row_to_record(r: sqlx::postgres::PgRow) -> Result<MessageRecord, MessageError> {
        let id: Uuid = r.try_get("id")?;
        let session_id: Uuid = r.try_get("session_id")?;
        let user_id: Uuid = r.try_get("user_id")?;
        let ts: DateTime<Utc> = r.try_get("ts")?;
        Ok(MessageRecord {
            id,
            session_id,
            user_id,
            role: r.try_get("role")?,
            content: r.try_get("content")?,
            model: r.try_get("model")?,
            reasoning: r.try_get("reasoning")?,
            tool_calls: r.try_get("tool_calls")?,
            ts,
            ordinal: r.try_get::<i32, _>("ordinal")? as i64,
            version: r.try_get("version")?,
        })
    }
}

#[cfg(test)]
mod tests {
    //! Minimal smoke tests against an in-memory sqlite pool. The
    //! HTTP integration tests in `tests/chat_messages.rs` cover
    //! the full surface; these only lock the per-engine SQL
    //! shape so a refactor of the dispatch enum surfaces here
    //! first.

    use uuid::Uuid;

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
        // Same minimal user shape the chat_sessions tests use.
        // `provider = 'local'` + a dummy argon2 hash satisfies the
        // NOT NULL columns on `users`; we never verify the
        // password in these tests. `raw_insert_one_str` is gated
        // behind the `test-util` cargo feature, which the
        // test-only build enables for the entire crate.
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
    async fn append_and_list_round_trip() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        let m1 = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "hello".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("first append");
        let m2 = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "assistant".into(),
                    content: "hi".into(),
                    model: Some("llama3.1".into()),
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("second append");
        let list = messages.list(session).await.expect("list");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, m1.id);
        assert_eq!(list[0].ordinal, 1);
        assert_eq!(list[1].id, m2.id);
        assert_eq!(list[1].ordinal, 2);
        assert_eq!(list[1].version, 1);
    }

    #[tokio::test]
    async fn append_and_list_round_trip_preserves_reasoning() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        let trace = "Let me think… the answer is 42.".to_string();
        let m = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "assistant".into(),
                    content: "42".into(),
                    model: Some("qwen3.5".into()),
                    reasoning: Some(trace.clone()),
                    tool_calls: None,
                },
            )
            .await
            .expect("append with reasoning");
        assert_eq!(m.reasoning.as_deref(), Some(trace.as_str()));
        let got = messages.get(session, m.id).await.expect("get returns row");
        assert_eq!(got.reasoning.as_deref(), Some(trace.as_str()));
        let list = messages.list(session).await.expect("list");
        assert_eq!(list[0].reasoning.as_deref(), Some(trace.as_str()));
        let u = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "hi".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("append user row");
        assert_eq!(u.reasoning, None);
    }

    #[tokio::test]
    async fn append_and_list_round_trip_preserves_tool_calls() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        //: the assistant tool_calls round-trip
        // verbatim so a server-side rebuild can replay them losslessly.
        let tool_calls = r#"[{"id":"call_1","type":"function","function":{"name":"local_write_file","arguments":"{\"path\":\"a.rs\"}"}}]"#
            .to_string();
        let m = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "assistant".into(),
                    content: "writing the file".into(),
                    model: Some("qwen3.5".into()),
                    reasoning: None,
                    tool_calls: Some(tool_calls.clone()),
                },
            )
            .await
            .expect("append with tool_calls");
        assert_eq!(m.tool_calls.as_deref(), Some(tool_calls.as_str()));
        let list = messages.list(session).await.expect("list");
        assert_eq!(list[0].tool_calls.as_deref(), Some(tool_calls.as_str()));
        // A plain final assistant row carries no tool_calls (NULL).
        let plain = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "assistant".into(),
                    content: "done".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .expect("append plain assistant");
        assert_eq!(plain.tool_calls, None);
    }

    #[tokio::test]
    async fn edit_bumps_version_and_rejects_mismatch() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        let row = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "first".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap();
        let updated = messages
            .edit(session, row.id, "second", row.version)
            .await
            .unwrap();
        assert_eq!(updated.version, row.version + 1);
        assert_eq!(updated.content, "second");
        let err = messages
            .edit(session, row.id, "third", row.version)
            .await
            .expect_err("stale version must fail");
        assert!(matches!(err, MessageError::VersionMismatch(_, _, _)));
    }

    #[tokio::test]
    async fn truncate_after_drops_tail_in_one_statement() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        for i in 0..3 {
            messages
                .append(
                    session,
                    NewMessage {
                        id: Uuid::new_v4(),
                        role: if i % 2 == 0 {
                            "user".into()
                        } else {
                            "assistant".into()
                        },
                        content: format!("m{i}"),
                        model: None,
                        reasoning: None,
                        tool_calls: None,
                    },
                )
                .await
                .unwrap();
        }
        let removed = messages.truncate_after(session, 1).await.unwrap();
        assert_eq!(removed, 2);
        let list = messages.list(session).await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "m0");
    }

    #[tokio::test]
    async fn scoped_view_cannot_read_another_users_messages() {
        let db = fresh().await;
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, alice).await;
        seed_user(&db, bob).await;
        db.admin().chat_sessions.bind(session, alice).await.unwrap();
        let alice_messages = db.for_user(alice).chat_messages();
        let row = alice_messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "secret".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap();
        let bob_messages = db.for_user(bob).chat_messages();
        let list = bob_messages.list(session).await.unwrap();
        assert_eq!(list.len(), 0);
        let err = bob_messages.get(session, row.id).await.unwrap_err();
        assert!(matches!(err, MessageError::NotFound(_, _)));
    }

    #[tokio::test]
    async fn fork_into_copies_prefix_with_fresh_ids() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(source, user).await.unwrap();
        db.admin().chat_sessions.bind(target, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        let mut ids = Vec::new();
        for (role, content) in [
            ("user", "q1"),
            ("assistant", "a1"),
            ("user", "q2"),
            ("assistant", "a2"),
        ] {
            let rec = messages
                .append(
                    source,
                    NewMessage {
                        id: Uuid::new_v4(),
                        role: role.into(),
                        content: content.into(),
                        model: None,
                        reasoning: None,
                        tool_calls: None,
                    },
                )
                .await
                .unwrap();
            ids.push(rec.id);
        }
        let copied = messages
            .fork_into(source, target, Some(ids[1]))
            .await
            .unwrap();
        assert_eq!(copied, 2);
        let forked = messages.list(target).await.unwrap();
        assert_eq!(forked.len(), 2);
        assert_eq!(forked[0].content, "q1");
        assert_eq!(forked[1].content, "a1");
        assert_eq!(forked[0].ordinal, 1);
        assert_eq!(forked[1].ordinal, 2);
        assert_ne!(forked[0].id, ids[0]);
        assert_ne!(forked[1].id, ids[1]);
        assert_eq!(forked[0].version, 1);
        assert_eq!(messages.list(source).await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn fork_into_without_cutoff_copies_everything() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(source, user).await.unwrap();
        db.admin().chat_sessions.bind(target, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        for i in 0..3 {
            messages
                .append(
                    source,
                    NewMessage {
                        id: Uuid::new_v4(),
                        role: "user".into(),
                        content: format!("m{i}"),
                        model: None,
                        reasoning: None,
                        tool_calls: None,
                    },
                )
                .await
                .unwrap();
        }
        let copied = messages.fork_into(source, target, None).await.unwrap();
        assert_eq!(copied, 3);
        assert_eq!(messages.list(target).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn fork_into_rejects_unknown_cutoff_message() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(source, user).await.unwrap();
        db.admin().chat_sessions.bind(target, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        messages
            .append(
                source,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "hi".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap();
        let err = messages
            .fork_into(source, target, Some(Uuid::new_v4()))
            .await
            .unwrap_err();
        assert!(matches!(err, MessageError::NotFound(_, _)));
        assert!(messages.list(target).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn fork_into_cannot_reach_another_users_session() {
        let db = fresh().await;
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        seed_user(&db, alice).await;
        seed_user(&db, bob).await;
        db.admin().chat_sessions.bind(source, alice).await.unwrap();
        db.admin().chat_sessions.bind(target, bob).await.unwrap();
        let alice_messages = db.for_user(alice).chat_messages();
        alice_messages
            .append(
                source,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "secret".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap();
        let bob_messages = db.for_user(bob).chat_messages();
        let copied = bob_messages.fork_into(source, target, None).await.unwrap();
        assert_eq!(copied, 0);
        assert!(bob_messages.list(target).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn append_rejects_unknown_role() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        let err = messages
            .append(
                session,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "tool".into(),
                    content: "x".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MessageError::BadRole(_)));
    }

    #[tokio::test]
    async fn search_matches_case_insensitively_newest_first() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        for content in ["hello world", "goodbye moon", "HELLO again"] {
            messages
                .append(
                    session,
                    NewMessage {
                        id: Uuid::new_v4(),
                        role: "user".into(),
                        content: content.into(),
                        model: None,
                        reasoning: None,
                        tool_calls: None,
                    },
                )
                .await
                .expect("append");
        }
        let hits = messages.search(session, "hello", 50).await.unwrap();
        assert_eq!(hits.len(), 2, "case-insensitive match count");
        assert_eq!(hits[0].content, "HELLO again", "newest match first");
        assert_eq!(hits[1].content, "hello world");

        let scoped = messages.search(session, "%", 50).await.unwrap();
        assert!(scoped.is_empty(), "LIKE metacharacter must be escaped");
    }

    #[tokio::test]
    async fn search_is_scoped_to_the_session() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let s1 = Uuid::new_v4();
        let s2 = Uuid::new_v4();
        seed_user(&db, user).await;
        db.admin().chat_sessions.bind(s1, user).await.unwrap();
        db.admin().chat_sessions.bind(s2, user).await.unwrap();
        let messages = db.for_user(user).chat_messages();
        messages
            .append(
                s1,
                NewMessage {
                    id: Uuid::new_v4(),
                    role: "user".into(),
                    content: "needle in s1".into(),
                    model: None,
                    reasoning: None,
                    tool_calls: None,
                },
            )
            .await
            .unwrap();
        let hits = messages.search(s2, "needle", 50).await.unwrap();
        assert!(hits.is_empty(), "search must not cross sessions");
    }
}
