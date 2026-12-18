//! Chat sessions repository
//!
//! Binds `(user_id, session_id)` rows so the documents + agent
//! paths can refuse a mismatched `X-Chat-Session-Id` header with
//! the same shape whether the row is missing OR bound to a
//! different user (security plan SEV 2).
//!
//! Callers that have already resolved a `user_id` should prefer
//! [`ChatSessions::for_user`] so the `WHERE user_id = ?` filter
//! cannot be accidentally dropped .

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, thiserror::Error)]
pub enum ChatSessionError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("chat session {0} is not bound to user {1}")]
    NotBound(Uuid, Uuid),
    #[error("chat session not found")]
    NotFound,
}

impl From<Error> for ChatSessionError {
    fn from(e: Error) -> Self {
        match e {
            Error::Database(inner) => ChatSessionError::Sqlx(inner),
            other => ChatSessionError::Sqlx(sqlx::Error::Protocol(other.to_string())),
        }
    }
}

/// One row of the per-user session list. Always scoped by `user_id`.
#[derive(Debug, Clone)]
pub struct ChatSessionSummary {
    pub id: Uuid,
    pub user_id: Uuid,
    pub created_at: String,
    pub last_seen_at: String,
    pub llm_provider: Option<String>,
    pub sandbox_id: Option<Uuid>,
    /// Migration 0028. Empty = not derived yet (set from the first
    /// user message by the LLM proxy, or via the rename route).
    pub title: String,
    /// Migration 0035: the chat-session
    /// worktree binding as raw JSON (`{"dest": …, "name": …}`),
    /// `None` when the session has no worktree. Parsed by the
    /// server layer; the DB only stores and forwards the text.
    pub worktree: Option<String>,
    /// Migration 0040 (X1): archive flag. Archived sessions stay
    /// fully functional (messages, worktree, binding) — the flag is
    /// a sidebar grouping only.
    pub archived: bool,
}

/// Escape a user-supplied search term for a `LIKE … ESCAPE '\'`
/// pattern so `%`, `_` and the escape char itself match literally.
/// Case-insensitivity is handled by the caller via `LOWER(...)` on
/// both sides (sqlite `LIKE` is ASCII-case-insensitive by default,
/// postgres `LIKE` is case-sensitive — `LOWER` on both sides makes
/// the two engines agree).
pub(crate) fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 4);
    for c in term.chars() {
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

#[derive(Debug, Clone)]
pub enum ChatSessions {
    Sqlite(sqlite::SqliteChatSessions),
    Postgres(postgres::PgChatSessions),
}

impl ChatSessions {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteChatSessions::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgChatSessions::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedChatSessions {
        ScopedChatSessions {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn bind(&self, session_id: Uuid, user_id: Uuid) -> Result<(), ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.bind(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.bind(session_id, user_id).await,
        }
    }

    pub async fn touch_and_verify(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<(), ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.touch_and_verify(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.touch_and_verify(session_id, user_id).await,
        }
    }

    /// Provider id stored on the session (`None` = the `internal`
    /// default).
    pub async fn get_llm_provider(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<String>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.get_llm_provider(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.get_llm_provider(session_id, user_id).await,
        }
    }

    pub async fn set_llm_provider(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        provider: Option<&str>,
    ) -> Result<(), ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_llm_provider(session_id, user_id, provider).await,
            ChatSessions::Postgres(s) => s.set_llm_provider(session_id, user_id, provider).await,
        }
    }

    /// The user's most recently active chat session id (the browser
    /// mints + binds one on boot and bumps `last_seen_at` on every
    /// documents request). Used by the scheduler's `report =
    /// "chat_session"` channel to deliver headless run reports into
    /// the session the user actually looks at. `None` when the user
    /// has no session bound yet.
    pub async fn latest_for_user(&self, user_id: Uuid) -> Result<Option<Uuid>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.latest_for_user(user_id).await,
            ChatSessions::Postgres(s) => s.latest_for_user(user_id).await,
        }
    }

    /// The user's sessions, most recently active first, capped at
    /// `limit`. Scoped by `user_id` — never a global list (plan
    /// 1796922474025 phase 0).
    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.list_for_user(user_id, limit).await,
            ChatSessions::Postgres(s) => s.list_for_user(user_id, limit).await,
        }
    }

    /// Sandbox attached to the session (migration 0025). `None` = no active sandbox.
    pub async fn get_sandbox(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<Uuid>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.get_sandbox(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.get_sandbox(session_id, user_id).await,
        }
    }

    pub async fn set_sandbox(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        sandbox_id: Option<Uuid>,
    ) -> Result<(), ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_sandbox(session_id, user_id, sandbox_id).await,
            ChatSessions::Postgres(s) => s.set_sandbox(session_id, user_id, sandbox_id).await,
        }
    }

    /// Chat-session worktree binding (migration 0035): raw JSON text or `None`. Scoped by
    /// `user_id` — a foreign session reads as `None`.
    pub async fn get_worktree(
        &self,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Result<Option<String>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.get_worktree(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.get_worktree(session_id, user_id).await,
        }
    }

    /// Set (or clear with `None`) the worktree binding of a session.
    /// Returns the row count so the caller can map 0 to a 404
    /// (foreign or missing session).
    pub async fn set_worktree(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        worktree: Option<&str>,
    ) -> Result<u64, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_worktree(session_id, user_id, worktree).await,
            ChatSessions::Postgres(s) => s.set_worktree(session_id, user_id, worktree).await,
        }
    }

    /// Rename a session (migration 0028). Returns the row count so
    /// the caller can map 0 to a 404 (foreign or missing session —
    /// indistinguishable).
    pub async fn set_title(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        title: &str,
    ) -> Result<u64, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_title(session_id, user_id, title).await,
            ChatSessions::Postgres(s) => s.set_title(session_id, user_id, title).await,
        }
    }

    /// Set the title only when it is still empty (used by the LLM
    /// proxy to derive the title from the first user message).
    pub async fn set_title_if_empty(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        title: &str,
    ) -> Result<u64, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_title_if_empty(session_id, user_id, title).await,
            ChatSessions::Postgres(p) => p.set_title_if_empty(session_id, user_id, title).await,
        }
    }

    /// Archive (or unarchive with `false`) a session (migration
    /// 0040, X1). Returns the row count so the caller can map 0 to
    /// a 404 (foreign or missing session — indistinguishable).
    pub async fn set_archived(
        &self,
        session_id: Uuid,
        user_id: Uuid,
        archived: bool,
    ) -> Result<u64, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.set_archived(session_id, user_id, archived).await,
            ChatSessions::Postgres(s) => s.set_archived(session_id, user_id, archived).await,
        }
    }

    /// The user's sessions with optional title filter and archive
    /// filter (migration 0040, X1). `q` is matched case-insensitively
    /// against the title (`LIKE %q%` with `%`/`_` escaped by the
    /// engines); `include_archived = false` drops archived sessions.
    /// Most recently active first, capped at `limit`.
    pub async fn list_filtered(
        &self,
        user_id: Uuid,
        limit: i64,
        q: Option<&str>,
        include_archived: bool,
    ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.list_filtered(user_id, limit, q, include_archived).await,
            ChatSessions::Postgres(s) => s.list_filtered(user_id, limit, q, include_archived).await,
        }
    }

    /// Delete a session row; `chat_messages` rows cascade (migration
    /// 0012). Scoped by `user_id` — a foreign id deletes nothing.
    pub async fn delete(&self, session_id: Uuid, user_id: Uuid) -> Result<u64, ChatSessionError> {
        match self {
            ChatSessions::Sqlite(s) => s.delete(session_id, user_id).await,
            ChatSessions::Postgres(s) => s.delete(session_id, user_id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedChatSessions {
    inner: ChatSessions,
    user_id: Uuid,
}

impl ScopedChatSessions {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn bind(&self, session_id: Uuid) -> Result<(), ChatSessionError> {
        self.inner.bind(session_id, self.user_id).await
    }

    pub async fn touch_and_verify(&self, session_id: Uuid) -> Result<(), ChatSessionError> {
        self.inner.touch_and_verify(session_id, self.user_id).await
    }

    pub async fn get_llm_provider(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.get_llm_provider(id, self.user_id).await
    }

    pub async fn set_llm_provider(
        &self,
        session_id: &str,
        provider: Option<&str>,
    ) -> Result<(), ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner
            .set_llm_provider(id, self.user_id, provider)
            .await
    }

    pub async fn latest(&self) -> Result<Option<Uuid>, ChatSessionError> {
        self.inner.latest_for_user(self.user_id).await
    }

    pub async fn list(&self, limit: i64) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
        self.inner.list_for_user(self.user_id, limit).await
    }

    pub async fn get_sandbox(&self, session_id: &str) -> Result<Option<Uuid>, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.get_sandbox(id, self.user_id).await
    }

    pub async fn set_sandbox(
        &self,
        session_id: &str,
        sandbox_id: Option<Uuid>,
    ) -> Result<(), ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.set_sandbox(id, self.user_id, sandbox_id).await
    }

    /// Chat-session worktree binding (migration 0035), raw JSON text
    /// or `None`.
    pub async fn get_worktree(&self, session_id: &str) -> Result<Option<String>, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.get_worktree(id, self.user_id).await
    }

    /// Set (or clear with `None`) the worktree binding; returns the
    /// row count (0 = foreign or missing session).
    pub async fn set_worktree(
        &self,
        session_id: &str,
        worktree: Option<&str>,
    ) -> Result<u64, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.set_worktree(id, self.user_id, worktree).await
    }

    pub async fn set_title(&self, session_id: &str, title: &str) -> Result<u64, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.set_title(id, self.user_id, title).await
    }

    pub async fn set_title_if_empty(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<u64, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.set_title_if_empty(id, self.user_id, title).await
    }

    /// Archive (or unarchive with `false`) a session; returns the row
    /// count (0 = foreign or missing session).
    pub async fn set_archived(
        &self,
        session_id: &str,
        archived: bool,
    ) -> Result<u64, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.set_archived(id, self.user_id, archived).await
    }

    /// Sessions with optional title filter + archive filter (X1).
    pub async fn list_filtered(
        &self,
        limit: i64,
        q: Option<&str>,
        include_archived: bool,
    ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
        self.inner
            .list_filtered(self.user_id, limit, q, include_archived)
            .await
    }

    pub async fn delete(&self, session_id: &str) -> Result<u64, ChatSessionError> {
        let id = Uuid::parse_str(session_id).map_err(|_| ChatSessionError::NotFound)?;
        self.inner.delete(id, self.user_id).await
    }
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::chat_sessions::{ChatSessionError, ChatSessionSummary, escape_like};

    #[derive(Clone, Debug)]
    pub struct SqliteChatSessions {
        pub pool: SqlitePool,
    }

    impl SqliteChatSessions {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn bind(&self, session_id: Uuid, user_id: Uuid) -> Result<(), ChatSessionError> {
            sqlx::query(
                "INSERT OR REPLACE INTO chat_sessions (id, user_id, created_at, last_seen_at) \
                 VALUES (?1, ?2, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn touch_and_verify(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<(), ChatSessionError> {
            let updated = sqlx::query(
                "UPDATE chat_sessions SET last_seen_at = CURRENT_TIMESTAMP \
                 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await?
            .rows_affected();
            if updated == 0 {
                return Err(ChatSessionError::NotBound(session_id, user_id));
            }
            Ok(())
        }

        pub async fn get_llm_provider(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<String>, ChatSessionError> {
            let row = sqlx::query(
                "SELECT llm_provider FROM chat_sessions WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<Option<String>, _>("llm_provider")
                    .ok()
                    .flatten()
            }))
        }

        pub async fn set_llm_provider(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            provider: Option<&str>,
        ) -> Result<(), ChatSessionError> {
            sqlx::query(
                "UPDATE chat_sessions SET llm_provider = ?3 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(provider)
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn latest_for_user(
            &self,
            user_id: Uuid,
        ) -> Result<Option<Uuid>, ChatSessionError> {
            let row = sqlx::query(
                "SELECT id FROM chat_sessions WHERE user_id = ?1 ORDER BY last_seen_at DESC LIMIT 1",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<String, _>("id")
                    .ok()
                    .and_then(|s| Uuid::parse_str(&s).ok())
            }))
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
        ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
            self.list_filtered(user_id, limit, None, false).await
        }

        pub async fn list_filtered(
            &self,
            user_id: Uuid,
            limit: i64,
            q: Option<&str>,
            include_archived: bool,
        ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
            use sqlx::Row;
            let mut sql = String::from(
                "SELECT id, user_id, created_at, last_seen_at, llm_provider, sandbox_id, title, \
                 worktree, archived FROM chat_sessions WHERE user_id = ?1",
            );
            if !include_archived {
                sql.push_str(" AND archived = 0");
            }
            let q = q.map(str::trim).filter(|s| !s.is_empty());
            if q.is_some() {
                sql.push_str(" AND LOWER(title) LIKE ?3 ESCAPE '\\'");
            }
            sql.push_str(" ORDER BY last_seen_at DESC LIMIT ?2");
            // The dynamic fragments above are fixed literals picked
            // by boolean flags; the user-supplied term only ever
            // enters through the bound `?3` parameter, so the
            // assembled statement is injection-safe (same rationale
            // as the `AssertSqlSafe` helpers in `lib.rs`).
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(limit);
            if let Some(q) = q {
                query = query.bind(format!("%{}%", escape_like(q)));
            }
            let rows = query.fetch_all(&self.pool).await?;
            Ok(rows
                .into_iter()
                .filter_map(|r| {
                    Some(ChatSessionSummary {
                        id: Uuid::parse_str(&r.try_get::<String, _>("id").ok()?).ok()?,
                        user_id: Uuid::parse_str(&r.try_get::<String, _>("user_id").ok()?).ok()?,
                        created_at: r.try_get("created_at").ok()?,
                        last_seen_at: r.try_get("last_seen_at").ok()?,
                        llm_provider: r
                            .try_get::<Option<String>, _>("llm_provider")
                            .ok()
                            .flatten(),
                        sandbox_id: r
                            .try_get::<Option<String>, _>("sandbox_id")
                            .ok()
                            .flatten()
                            .and_then(|s| Uuid::parse_str(&s).ok()),
                        title: r.try_get::<String, _>("title").unwrap_or_default(),
                        worktree: r.try_get::<Option<String>, _>("worktree").ok().flatten(),
                        archived: r.try_get::<i64, _>("archived").unwrap_or(0) != 0,
                    })
                })
                .collect())
        }

        pub async fn get_sandbox(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<Uuid>, ChatSessionError> {
            let row =
                sqlx::query("SELECT sandbox_id FROM chat_sessions WHERE id = ?1 AND user_id = ?2")
                    .bind(session_id.to_string())
                    .bind(user_id.to_string())
                    .fetch_optional(&self.pool)
                    .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<Option<String>, _>("sandbox_id")
                    .ok()
                    .flatten()
                    .and_then(|s| Uuid::parse_str(&s).ok())
            }))
        }

        pub async fn set_sandbox(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            sandbox_id: Option<Uuid>,
        ) -> Result<(), ChatSessionError> {
            let updated = sqlx::query(
                "UPDATE chat_sessions SET sandbox_id = ?3 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(sandbox_id.map(|s| s.to_string()))
            .execute(&self.pool)
            .await?
            .rows_affected();
            if updated == 0 {
                return Err(ChatSessionError::NotBound(session_id, user_id));
            }
            Ok(())
        }

        pub async fn get_worktree(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<String>, ChatSessionError> {
            let row =
                sqlx::query("SELECT worktree FROM chat_sessions WHERE id = ?1 AND user_id = ?2")
                    .bind(session_id.to_string())
                    .bind(user_id.to_string())
                    .fetch_optional(&self.pool)
                    .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| r.try_get::<Option<String>, _>("worktree").ok().flatten()))
        }

        pub async fn set_worktree(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            worktree: Option<&str>,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET worktree = ?3 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(worktree)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_title(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            title: &str,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET title = ?3, last_seen_at = CURRENT_TIMESTAMP \
                 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(title)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_title_if_empty(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            title: &str,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET title = ?3 WHERE id = ?1 AND user_id = ?2 AND title = ''",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(title)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_archived(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            archived: bool,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET archived = ?3 WHERE id = ?1 AND user_id = ?2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(i64::from(archived))
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn delete(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query("DELETE FROM chat_sessions WHERE id = ?1 AND user_id = ?2")
                .bind(session_id.to_string())
                .bind(user_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::chat_sessions::{ChatSessionError, ChatSessionSummary, escape_like};

    #[derive(Clone, Debug)]
    pub struct PgChatSessions {
        pub pool: PgPool,
    }

    impl PgChatSessions {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn bind(&self, session_id: Uuid, user_id: Uuid) -> Result<(), ChatSessionError> {
            let now = chrono::Utc::now().to_rfc3339();
            sqlx::query(
                "INSERT INTO chat_sessions (id, user_id, created_at, last_seen_at) \
                 VALUES ($1, $2, $3, $3) \
                 ON CONFLICT (id) DO UPDATE SET user_id = EXCLUDED.user_id, last_seen_at = $3",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(&now)
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn touch_and_verify(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<(), ChatSessionError> {
            let updated = sqlx::query(
                "UPDATE chat_sessions SET last_seen_at = $3 \
                 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?
            .rows_affected();
            if updated == 0 {
                return Err(ChatSessionError::NotBound(session_id, user_id));
            }
            Ok(())
        }

        pub async fn get_llm_provider(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<String>, ChatSessionError> {
            let row = sqlx::query(
                "SELECT llm_provider FROM chat_sessions WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<Option<String>, _>("llm_provider")
                    .ok()
                    .flatten()
            }))
        }

        pub async fn set_llm_provider(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            provider: Option<&str>,
        ) -> Result<(), ChatSessionError> {
            sqlx::query(
                "UPDATE chat_sessions SET llm_provider = $3 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(provider)
            .execute(&self.pool)
            .await?;
            Ok(())
        }

        pub async fn latest_for_user(
            &self,
            user_id: Uuid,
        ) -> Result<Option<Uuid>, ChatSessionError> {
            let row = sqlx::query(
                "SELECT id FROM chat_sessions WHERE user_id = $1 ORDER BY last_seen_at DESC LIMIT 1",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<String, _>("id")
                    .ok()
                    .and_then(|s| Uuid::parse_str(&s).ok())
            }))
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
        ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
            self.list_filtered(user_id, limit, None, false).await
        }

        pub async fn list_filtered(
            &self,
            user_id: Uuid,
            limit: i64,
            q: Option<&str>,
            include_archived: bool,
        ) -> Result<Vec<ChatSessionSummary>, ChatSessionError> {
            use sqlx::Row;
            let mut sql = String::from(
                "SELECT id, user_id, created_at, last_seen_at, llm_provider, sandbox_id, title, \
                 worktree, archived FROM chat_sessions WHERE user_id = $1",
            );
            if !include_archived {
                sql.push_str(" AND archived = 0");
            }
            let q = q.map(str::trim).filter(|s| !s.is_empty());
            if q.is_some() {
                sql.push_str(" AND LOWER(title) LIKE $3 ESCAPE '\\'");
            }
            sql.push_str(" ORDER BY last_seen_at DESC LIMIT $2");
            // Fixed-literal fragments only; the search term enters
            // through the bound `$3` parameter (see the sqlite
            // twin for the full rationale).
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(limit);
            if let Some(q) = q {
                query = query.bind(format!("%{}%", escape_like(q)));
            }
            let rows = query.fetch_all(&self.pool).await?;
            Ok(rows
                .into_iter()
                .filter_map(|r| {
                    Some(ChatSessionSummary {
                        id: Uuid::parse_str(&r.try_get::<String, _>("id").ok()?).ok()?,
                        user_id: Uuid::parse_str(&r.try_get::<String, _>("user_id").ok()?).ok()?,
                        created_at: r.try_get("created_at").ok()?,
                        last_seen_at: r.try_get("last_seen_at").ok()?,
                        llm_provider: r
                            .try_get::<Option<String>, _>("llm_provider")
                            .ok()
                            .flatten(),
                        sandbox_id: r
                            .try_get::<Option<String>, _>("sandbox_id")
                            .ok()
                            .flatten()
                            .and_then(|s| Uuid::parse_str(&s).ok()),
                        title: r.try_get::<String, _>("title").unwrap_or_default(),
                        worktree: r.try_get::<Option<String>, _>("worktree").ok().flatten(),
                        archived: r.try_get::<i32, _>("archived").unwrap_or(0) != 0,
                    })
                })
                .collect())
        }

        pub async fn get_sandbox(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<Uuid>, ChatSessionError> {
            let row =
                sqlx::query("SELECT sandbox_id FROM chat_sessions WHERE id = $1 AND user_id = $2")
                    .bind(session_id.to_string())
                    .bind(user_id.to_string())
                    .fetch_optional(&self.pool)
                    .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| {
                r.try_get::<Option<String>, _>("sandbox_id")
                    .ok()
                    .flatten()
                    .and_then(|s| Uuid::parse_str(&s).ok())
            }))
        }

        pub async fn set_sandbox(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            sandbox_id: Option<Uuid>,
        ) -> Result<(), ChatSessionError> {
            let updated = sqlx::query(
                "UPDATE chat_sessions SET sandbox_id = $3 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(sandbox_id.map(|s| s.to_string()))
            .execute(&self.pool)
            .await?
            .rows_affected();
            if updated == 0 {
                return Err(ChatSessionError::NotBound(session_id, user_id));
            }
            Ok(())
        }

        pub async fn get_worktree(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<Option<String>, ChatSessionError> {
            let row =
                sqlx::query("SELECT worktree FROM chat_sessions WHERE id = $1 AND user_id = $2")
                    .bind(session_id.to_string())
                    .bind(user_id.to_string())
                    .fetch_optional(&self.pool)
                    .await?;
            use sqlx::Row;
            Ok(row.and_then(|r| r.try_get::<Option<String>, _>("worktree").ok().flatten()))
        }

        pub async fn set_worktree(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            worktree: Option<&str>,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET worktree = $3 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(worktree)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_title(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            title: &str,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET title = $3, last_seen_at = $4 \
                 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(title)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_title_if_empty(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            title: &str,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET title = $3 WHERE id = $1 AND user_id = $2 AND title = ''",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(title)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_archived(
            &self,
            session_id: Uuid,
            user_id: Uuid,
            archived: bool,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query(
                "UPDATE chat_sessions SET archived = $3 WHERE id = $1 AND user_id = $2",
            )
            .bind(session_id.to_string())
            .bind(user_id.to_string())
            .bind(i32::from(archived))
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn delete(
            &self,
            session_id: Uuid,
            user_id: Uuid,
        ) -> Result<u64, ChatSessionError> {
            let res = sqlx::query("DELETE FROM chat_sessions WHERE id = $1 AND user_id = $2")
                .bind(session_id.to_string())
                .bind(user_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}

#[cfg(test)]
mod tests {
    //! Smoke tests for the X1 archive flag + title search, against an
    //! in-memory sqlite pool. The HTTP surface is covered by
    //! `tests/chat_sessions_cross_user_e2e.rs`; these lock the
    //! per-engine SQL shape (the `archived` column decode, the
    //! dynamic `list_filtered` fragments, the escaped `LIKE`).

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

    #[test]
    fn escape_like_escapes_wildcards_and_itself() {
        assert_eq!(escape_like("plain"), "plain");
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("back\\slash"), "back\\\\slash");
        assert_eq!(escape_like("%_\\mixed"), "\\%\\_\\\\mixed");
    }

    #[tokio::test]
    async fn archive_round_trip_and_title_filter() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        seed_user(&db, user).await;
        let sessions = db.admin().chat_sessions;
        let s1 = Uuid::new_v4();
        let s2 = Uuid::new_v4();
        sessions.bind(s1, user).await.unwrap();
        sessions.bind(s2, user).await.unwrap();
        sessions.set_title(s1, user, "Alpha project").await.unwrap();
        sessions.set_title(s2, user, "axb literal").await.unwrap();

        // Default list excludes nothing yet; both sessions unarchived.
        let list = sessions
            .list_filtered(user, 100, None, false)
            .await
            .unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|r| !r.archived));

        // Archive s1: default list drops it, include_archived keeps it.
        assert_eq!(sessions.set_archived(s1, user, true).await.unwrap(), 1);
        let default_list = sessions
            .list_filtered(user, 100, None, false)
            .await
            .unwrap();
        assert_eq!(default_list.len(), 1);
        assert_eq!(default_list[0].id, s2);
        let all = sessions.list_filtered(user, 100, None, true).await.unwrap();
        let archived: Vec<_> = all.iter().filter(|r| r.archived).collect();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].id, s1);

        // Title filter: case-insensitive, `_` escaped (literal match).
        let hits = sessions
            .list_filtered(user, 100, Some("ALPHA"), true)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, s1);
        let underscore = sessions
            .list_filtered(user, 100, Some("a_b"), true)
            .await
            .unwrap();
        assert!(underscore.is_empty(), "underscore must be escaped");

        // Un-archive: back in the default list.
        assert_eq!(sessions.set_archived(s1, user, false).await.unwrap(), 1);
        let default_list = sessions
            .list_filtered(user, 100, None, false)
            .await
            .unwrap();
        assert_eq!(default_list.len(), 2);

        // Foreign / missing session: 0 rows, indistinguishable.
        let other = Uuid::new_v4();
        seed_user(&db, other).await;
        assert_eq!(sessions.set_archived(s1, other, true).await.unwrap(), 0);
        assert_eq!(
            sessions
                .set_archived(Uuid::new_v4(), user, true)
                .await
                .unwrap(),
            0
        );
    }
}
