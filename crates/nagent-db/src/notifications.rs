//! Notifications repository (N7 notification center).
//!
//! Mirrors [`crate::reminders`] in shape: an engine-agnostic
//! [`Notifications`] enum that owns the per-engine SQL and a
//! [`ScopedNotifications`] view that drops the `user_id` argument
//! from its per-row methods, so a handler holding a scoped view
//! cannot accidentally read or mutate another user's rows.
//!
//! v1 persists the two EventHub events that already fire through the
//! reminders hub (`reminder` + `schedule_report`); the bell badge
//! counts the unread rows. The list is ordered unread-first then
//! newest-first — the panel shows what needs attention on top.
//!
//! ## Binding + timestamp rules
//!
//! Every UUID column is TEXT on both engines, so every binding goes
//! through `.to_string()` (no engine-specific UUID encoding). Every
//! timestamp is bound as a fixed-width RFC 3339 UTC string
//! (`SecondsFormat::Millis`, always `Z`) — the same contract
//! [`crate::reminders`] uses, which keeps the `created_at DESC`
//! ordering chronological on the TEXT column.

use chrono::{DateTime, SecondsFormat, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewNotification, NotificationRow};

/// Maximum number of rows the bell panel returns in one pass. A user
/// accumulates a bounded set of notifications (they get read), so
/// this cap only guards a pathological table.
pub const LIST_HARD_LIMIT: i64 = 200;

/// Format a timestamp as the fixed-width RFC 3339 UTC string every
/// `notifications` timestamp column stores.
pub fn fmt_ts(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Parse one of the stored fixed-width RFC 3339 strings. Falls back
/// to `Utc::now()` on an unparseable value — the same lenient posture
/// [`crate::project_memories`] uses (a corrupt timestamp must not
/// break the whole list).
fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[derive(Debug, Clone)]
pub enum Notifications {
    Sqlite(sqlite::SqliteNotifications),
    Postgres(postgres::PgNotifications),
}

impl Notifications {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteNotifications::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgNotifications::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`. The returned
    /// [`ScopedNotifications`] drops the `user_id` argument on its
    /// per-row methods, so a caller holding a scoped view cannot
    /// accidentally drop the `WHERE user_id = ?` filter.
    pub fn for_user(&self, user_id: Uuid) -> ScopedNotifications {
        ScopedNotifications {
            inner: self.clone(),
            user_id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedNotifications {
    inner: Notifications,
    user_id: Uuid,
}

impl ScopedNotifications {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// The user's notifications, unread first then newest first,
    /// capped at `limit` rows (the routes pass the panel size).
    pub async fn list(&self, limit: i64) -> Result<Vec<NotificationRow>, Error> {
        let limit = limit.clamp(1, LIST_HARD_LIMIT);
        match &self.inner {
            Notifications::Sqlite(s) => s.list(self.user_id, limit).await,
            Notifications::Postgres(s) => s.list(self.user_id, limit).await,
        }
    }

    /// Number of unread rows for the user — the bell badge count.
    pub async fn unread_count(&self) -> Result<i64, Error> {
        match &self.inner {
            Notifications::Sqlite(s) => s.unread_count(self.user_id).await,
            Notifications::Postgres(s) => s.unread_count(self.user_id).await,
        }
    }

    /// Insert one fresh unread notification. The id and `created_at`
    /// are minted server-side; the caller only supplies the content.
    pub async fn insert(&self, req: NewNotification) -> Result<NotificationRow, Error> {
        match &self.inner {
            Notifications::Sqlite(s) => s.insert(self.user_id, req).await,
            Notifications::Postgres(s) => s.insert(self.user_id, req).await,
        }
    }

    /// Mark one notification read. Returns whether the row flipped
    /// (false covers already-read AND not-your-row — a probing caller
    /// cannot tell the cases apart, the [`crate::memories`] contract).
    pub async fn mark_read(&self, id: Uuid) -> Result<bool, Error> {
        match &self.inner {
            Notifications::Sqlite(s) => s.mark_read(self.user_id, id).await,
            Notifications::Postgres(s) => s.mark_read(self.user_id, id).await,
        }
    }

    /// Mark every unread notification read. Returns the number of
    /// rows flipped.
    pub async fn mark_all_read(&self) -> Result<u64, Error> {
        match &self.inner {
            Notifications::Sqlite(s) => s.mark_all_read(self.user_id).await,
            Notifications::Postgres(s) => s.mark_all_read(self.user_id).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::Utc;
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewNotification, NotificationRow};

    use super::{fmt_ts, parse_ts};

    #[derive(Clone, Debug)]
    pub struct SqliteNotifications {
        pub pool: SqlitePool,
    }

    impl SqliteNotifications {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid, limit: i64) -> Result<Vec<NotificationRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, kind, title, body, read, created_at, source_id \
                 FROM notifications \
                 WHERE user_id = ? \
                 ORDER BY read ASC, created_at DESC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_sqlite).collect()
        }

        pub async fn unread_count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS cnt FROM notifications \
                 WHERE user_id = ? AND read = 0",
            )
            .bind(user_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get::<i64, _>("cnt")?)
        }

        pub async fn insert(
            &self,
            user_id: Uuid,
            req: NewNotification,
        ) -> Result<NotificationRow, Error> {
            let id = Uuid::new_v4();
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO notifications \
                    (id, user_id, kind, title, body, read, created_at, source_id) \
                 VALUES (?, ?, ?, ?, ?, 0, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.kind)
            .bind(&req.title)
            .bind(&req.body)
            .bind(fmt_ts(now))
            .bind(req.source_id.as_deref())
            .execute(&self.pool)
            .await?;
            Ok(NotificationRow {
                id,
                user_id,
                kind: req.kind,
                title: req.title,
                body: req.body,
                read: false,
                created_at: now,
                source_id: req.source_id,
            })
        }

        pub async fn mark_read(&self, user_id: Uuid, id: Uuid) -> Result<bool, Error> {
            let res = sqlx::query(
                "UPDATE notifications SET read = 1 \
                 WHERE user_id = ? AND id = ? AND read = 0",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() > 0)
        }

        pub async fn mark_all_read(&self, user_id: Uuid) -> Result<u64, Error> {
            let res =
                sqlx::query("UPDATE notifications SET read = 1 WHERE user_id = ? AND read = 0")
                    .bind(user_id.to_string())
                    .execute(&self.pool)
                    .await?;
            Ok(res.rows_affected())
        }
    }

    fn row_from_sqlite(row: sqlx::sqlite::SqliteRow) -> Result<NotificationRow, Error> {
        Ok(NotificationRow {
            id: Uuid::parse_str(row.try_get::<String, _>("id")?.as_str())?,
            user_id: Uuid::parse_str(row.try_get::<String, _>("user_id")?.as_str())?,
            kind: row.try_get("kind")?,
            title: row.try_get("title")?,
            body: row.try_get("body")?,
            read: row.try_get::<i64, _>("read")? != 0,
            created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
            source_id: row.try_get("source_id")?,
        })
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewNotification, NotificationRow};

    #[derive(Clone, Debug)]
    pub struct PgNotifications {
        pub pool: PgPool,
    }

    impl PgNotifications {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid, limit: i64) -> Result<Vec<NotificationRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, kind, title, body, read, created_at, source_id \
                 FROM notifications \
                 WHERE user_id = $1 \
                 ORDER BY read ASC, created_at DESC LIMIT $2",
            )
            .bind(user_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_pg).collect()
        }

        pub async fn unread_count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS cnt FROM notifications \
                 WHERE user_id = $1 AND read = FALSE",
            )
            .bind(user_id)
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get::<i64, _>("cnt")?)
        }

        pub async fn insert(
            &self,
            user_id: Uuid,
            req: NewNotification,
        ) -> Result<NotificationRow, Error> {
            let id = Uuid::new_v4();
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO notifications \
                    (id, user_id, kind, title, body, read, created_at, source_id) \
                 VALUES ($1, $2, $3, $4, $5, FALSE, $6, $7)",
            )
            .bind(id)
            .bind(user_id)
            .bind(&req.kind)
            .bind(&req.title)
            .bind(&req.body)
            .bind(now)
            .bind(req.source_id.as_deref())
            .execute(&self.pool)
            .await?;
            Ok(NotificationRow {
                id,
                user_id,
                kind: req.kind,
                title: req.title,
                body: req.body,
                read: false,
                created_at: now,
                source_id: req.source_id,
            })
        }

        pub async fn mark_read(&self, user_id: Uuid, id: Uuid) -> Result<bool, Error> {
            let res = sqlx::query(
                "UPDATE notifications SET read = TRUE \
                 WHERE user_id = $1 AND id = $2 AND read = FALSE",
            )
            .bind(user_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() > 0)
        }

        pub async fn mark_all_read(&self, user_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE notifications SET read = TRUE WHERE user_id = $1 AND read = FALSE",
            )
            .bind(user_id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }

    fn row_from_pg(row: sqlx::postgres::PgRow) -> Result<NotificationRow, Error> {
        Ok(NotificationRow {
            id: row.try_get::<Uuid, _>("id")?,
            user_id: row.try_get::<Uuid, _>("user_id")?,
            kind: row.try_get("kind")?,
            title: row.try_get("title")?,
            body: row.try_get("body")?,
            read: row.try_get::<bool, _>("read")?,
            created_at: row.try_get::<DateTime<Utc>, _>("created_at")?,
            source_id: row.try_get("source_id")?,
        })
    }
}
