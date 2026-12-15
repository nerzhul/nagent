//! `chat_message_blocks` repository — the per-turn ordered block
//! timeline (chat turn timeline UI, phase 4, migration `0043`).
//!
//! One assistant turn persists as an ordered sequence of blocks
//! (`reasoning` / `text` / `tool`) so a reload renders exactly what
//! the live stream showed — narration rounds included — instead of
//! the two flat `chat_messages` columns. `content` / `reasoning`
//! keep their meaning for the L7 wire rebuild and old clients.
//!
//! Ownership mirrors [`crate::chat_tool_events`]: every row carries
//! `(user_id, session_id)` and the [`ScopedChatMessageBlocks`] view
//! never takes a `user_id` argument, so the `WHERE user_id = ?`
//! filter cannot be dropped by accident. `message_id` cascades with
//! the parent message.
//!
//! ## Dual-backend
//!
//! Same `Inner { Sqlite, Postgres }` pattern as
//! [`crate::chat_compactions`]; only the placeholder syntax differs.
//! UUIDs bind as TEXT strings.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, Clone)]
pub struct BlockRecord {
    pub message_id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    /// Position in the turn timeline (0-based, contiguous).
    pub ordinal: i64,
    /// `reasoning` | `text` | `tool`.
    pub kind: String,
    /// Raw payload: the block text for `reasoning`/`text`, the JSON
    /// `{"tool_call_id": "…"}` for `tool`.
    pub payload: String,
}

#[derive(Debug, Clone)]
pub struct NewBlock {
    pub ordinal: i64,
    pub kind: String,
    pub payload: String,
}

impl NewBlock {
    pub fn text(ordinal: i64, payload: impl Into<String>) -> Self {
        Self {
            ordinal,
            kind: "text".to_string(),
            payload: payload.into(),
        }
    }

    pub fn reasoning(ordinal: i64, payload: impl Into<String>) -> Self {
        Self {
            ordinal,
            kind: "reasoning".to_string(),
            payload: payload.into(),
        }
    }

    pub fn tool(ordinal: i64, tool_call_id: &str) -> Self {
        Self {
            ordinal,
            kind: "tool".to_string(),
            payload: serde_json::json!({ "tool_call_id": tool_call_id }).to_string(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BlockError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}

impl From<Error> for BlockError {
    fn from(e: Error) -> Self {
        match e {
            Error::Database(inner) => BlockError::Sqlx(inner),
            other => BlockError::Sqlx(sqlx::Error::Protocol(other.to_string())),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatMessageBlocks {
    inner: Inner,
}

#[derive(Clone, Debug)]
enum Inner {
    Sqlite(sqlite::SqliteChatMessageBlocks),
    Postgres(postgres::PgChatMessageBlocks),
}

impl ChatMessageBlocks {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self {
                inner: Inner::Sqlite(sqlite::SqliteChatMessageBlocks::new(p.clone())),
            },
            AnyPool::Postgres(p) => Self {
                inner: Inner::Postgres(postgres::PgChatMessageBlocks::new(p.clone())),
            },
        }
    }

    /// Scope per-user operations to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedChatMessageBlocks {
        ScopedChatMessageBlocks {
            inner: self.clone(),
            user_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedChatMessageBlocks {
    inner: ChatMessageBlocks,
    user_id: Uuid,
}

impl ScopedChatMessageBlocks {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// Replace the message's block timeline atomically (delete +
    /// re-insert in one transaction). Idempotent: a re-persisted turn
    /// overwrites its own blocks and nothing else.
    pub async fn replace_for_message(
        &self,
        session_id: Uuid,
        message_id: Uuid,
        blocks: &[NewBlock],
    ) -> Result<(), BlockError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => {
                s.replace_for_message(self.user_id, session_id, message_id, blocks)
                    .await
            }
            Inner::Postgres(p) => {
                p.replace_for_message(self.user_id, session_id, message_id, blocks)
                    .await
            }
        }
    }

    /// Every block of the session, ordered by `(message_id, ordinal)`
    /// — within one message the ordinal order is the timeline order.
    pub async fn list_for_session(&self, session_id: Uuid) -> Result<Vec<BlockRecord>, BlockError> {
        match &self.inner.inner {
            Inner::Sqlite(s) => s.list_for_session(self.user_id, session_id).await,
            Inner::Postgres(p) => p.list_for_session(self.user_id, session_id).await,
        }
    }
}

pub(crate) mod sqlite {
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::chat_message_blocks::{BlockError, BlockRecord, NewBlock};

    #[derive(Clone, Debug)]
    pub struct SqliteChatMessageBlocks {
        pub pool: SqlitePool,
    }

    impl SqliteChatMessageBlocks {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn replace_for_message(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
            blocks: &[NewBlock],
        ) -> Result<(), BlockError> {
            let mut tx = self.pool.begin().await?;
            sqlx::query(
                "DELETE FROM chat_message_blocks \
                 WHERE user_id = ?1 AND session_id = ?2 AND message_id = ?3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .execute(&mut *tx)
            .await?;
            for block in blocks {
                sqlx::query(
                    "INSERT INTO chat_message_blocks \
                     (message_id, session_id, user_id, ordinal, kind, payload) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .bind(message_id.to_string())
                .bind(session_id.to_string())
                .bind(user_id.to_string())
                .bind(block.ordinal)
                .bind(&block.kind)
                .bind(&block.payload)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(())
        }

        pub async fn list_for_session(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<BlockRecord>, BlockError> {
            let rows = sqlx::query(
                "SELECT message_id, session_id, user_id, ordinal, kind, payload \
                 FROM chat_message_blocks \
                 WHERE user_id = ?1 AND session_id = ?2 \
                 ORDER BY message_id, ordinal",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter()
                .map(row_to_record)
                .collect::<Result<Vec<_>, _>>()
        }
    }

    fn row_to_record(r: &sqlx::sqlite::SqliteRow) -> Result<BlockRecord, BlockError> {
        let message_id: String = r.try_get("message_id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        Ok(BlockRecord {
            message_id: Uuid::parse_str(&message_id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            ordinal: r.try_get("ordinal")?,
            kind: r.try_get("kind")?,
            payload: r.try_get("payload")?,
        })
    }
}

pub(crate) mod postgres {
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::chat_message_blocks::{BlockError, BlockRecord, NewBlock};

    #[derive(Clone, Debug)]
    pub struct PgChatMessageBlocks {
        pub pool: PgPool,
    }

    impl PgChatMessageBlocks {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn replace_for_message(
            &self,
            user_id: Uuid,
            session_id: Uuid,
            message_id: Uuid,
            blocks: &[NewBlock],
        ) -> Result<(), BlockError> {
            let mut tx = self.pool.begin().await?;
            sqlx::query(
                "DELETE FROM chat_message_blocks \
                 WHERE user_id = $1 AND session_id = $2 AND message_id = $3",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .bind(message_id.to_string())
            .execute(&mut *tx)
            .await?;
            for block in blocks {
                sqlx::query(
                    "INSERT INTO chat_message_blocks \
                     (message_id, session_id, user_id, ordinal, kind, payload) \
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(message_id.to_string())
                .bind(session_id.to_string())
                .bind(user_id.to_string())
                .bind(block.ordinal)
                .bind(&block.kind)
                .bind(&block.payload)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(())
        }

        pub async fn list_for_session(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<BlockRecord>, BlockError> {
            let rows = sqlx::query(
                "SELECT message_id, session_id, user_id, ordinal, kind, payload \
                 FROM chat_message_blocks \
                 WHERE user_id = $1 AND session_id = $2 \
                 ORDER BY message_id, ordinal",
            )
            .bind(user_id.to_string())
            .bind(session_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter()
                .map(row_to_record)
                .collect::<Result<Vec<_>, _>>()
        }
    }

    fn row_to_record(r: &sqlx::postgres::PgRow) -> Result<BlockRecord, BlockError> {
        let message_id: String = r.try_get("message_id")?;
        let session_id: String = r.try_get("session_id")?;
        let user_id: String = r.try_get("user_id")?;
        Ok(BlockRecord {
            message_id: Uuid::parse_str(&message_id).expect("DB UUID must parse"),
            session_id: Uuid::parse_str(&session_id).expect("DB UUID must parse"),
            user_id: Uuid::parse_str(&user_id).expect("DB UUID must parse"),
            ordinal: r.try_get("ordinal")?,
            kind: r.try_get("kind")?,
            payload: r.try_get("payload")?,
        })
    }
}
#[cfg(test)]
mod tests {
    //! Smoke tests against an in-memory sqlite pool — the same shape
    //! the `chat_compactions` tests use. The HTTP-level behaviour is
    //! covered by `chat_turn_blocks_e2e.rs`.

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

    async fn seed_message(db: &crate::Db, user: Uuid, session: Uuid) -> Uuid {
        db.admin().chat_sessions.bind(session, user).await.unwrap();
        let msg = crate::chat_messages::NewMessage {
            id: Uuid::new_v4(),
            role: "assistant".to_string(),
            content: "the answer".to_string(),
            model: None,
            reasoning: None,
            tool_calls: None,
        };
        let rec = db
            .for_user(user)
            .chat_messages()
            .append(session, msg)
            .await
            .expect("message append");
        rec.id
    }

    #[tokio::test]
    async fn replace_then_list_round_trip_in_order() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        let message = seed_message(&db, user, session).await;
        let blocks = db.for_user(user).chat_message_blocks();

        assert!(blocks.list_for_session(session).await.unwrap().is_empty());

        blocks
            .replace_for_message(
                session,
                message,
                &[
                    NewBlock::reasoning(0, "thinking trace"),
                    NewBlock::text(1, "narration round"),
                    NewBlock::tool(2, "call_dt1"),
                    NewBlock::text(3, "the answer"),
                ],
            )
            .await
            .unwrap();

        let got = blocks.list_for_session(session).await.unwrap();
        assert_eq!(got.len(), 4);
        let kinds: Vec<&str> = got.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["reasoning", "text", "tool", "text"]);
        let ordinals: Vec<i64> = got.iter().map(|b| b.ordinal).collect();
        assert_eq!(ordinals, [0, 1, 2, 3]);
        assert_eq!(got[0].payload, "thinking trace");
        assert_eq!(
            got[2].payload, r#"{"tool_call_id":"call_dt1"}"#,
            "the tool payload is the tool_call_id join JSON"
        );
        assert_eq!(got[3].payload, "the answer");
        assert!(
            got.iter()
                .all(|b| b.message_id == message && b.user_id == user)
        );
    }

    #[tokio::test]
    async fn replace_is_idempotent_per_message() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        let message = seed_message(&db, user, session).await;
        let blocks = db.for_user(user).chat_message_blocks();

        blocks
            .replace_for_message(
                session,
                message,
                &[
                    NewBlock::text(0, "v1"),
                    NewBlock::text(1, "v2"),
                    NewBlock::text(2, "v3"),
                ],
            )
            .await
            .unwrap();
        blocks
            .replace_for_message(session, message, &[NewBlock::text(0, "only")])
            .await
            .unwrap();

        let got = blocks.list_for_session(session).await.unwrap();
        assert_eq!(
            got.len(),
            1,
            "the second replace must clear the first timeline"
        );
        assert_eq!(got[0].payload, "only");
    }

    #[tokio::test]
    async fn scoped_view_is_invisible_across_users() {
        let db = fresh().await;
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, alice).await;
        seed_user(&db, bob).await;
        let message = seed_message(&db, alice, session).await;
        db.for_user(alice)
            .chat_message_blocks()
            .replace_for_message(session, message, &[NewBlock::text(0, "alice's turn")])
            .await
            .unwrap();
        assert!(
            db.for_user(bob)
                .chat_message_blocks()
                .list_for_session(session)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn message_delete_cascades() {
        let db = fresh().await;
        let user = Uuid::new_v4();
        let session = Uuid::new_v4();
        seed_user(&db, user).await;
        let message = seed_message(&db, user, session).await;
        let blocks = db.for_user(user).chat_message_blocks();
        blocks
            .replace_for_message(session, message, &[NewBlock::text(0, "doomed")])
            .await
            .unwrap();
        db.for_user(user)
            .chat_messages()
            .delete(session, message)
            .await
            .unwrap();
        assert!(blocks.list_for_session(session).await.unwrap().is_empty());
    }
}
