//! Reminders repository (consolidated plan §3.1 L1 — reminders +
//! timers + activity center, migration 0041).
//!
//! Mirrors [`crate::project_memories`] in shape: an engine-agnostic
//! [`Reminders`] enum that owns the per-engine SQL and a
//! [`ScopedReminders`] view that drops the `user_id` argument from
//! its per-row methods. Unlike the memory tables the rows are
//! plaintext (a reminder message is not a credential — AGENTS.md §6
//! only bounds secrets), so no encryption adapter sits on top.
//!
//! Two access paths, same split as [`crate::schedules`]:
//!
//! - the **scoped** view (`for_user`) serves the HTTP routes and the
//!   `reminder_*` agents — every per-row method filters by `user_id`
//!   so a handler cannot read or mutate another user's rows;
//! - the **unscoped** `due` / `mark_fired` pair serves the boot
//!   supervisor, which claims every user's due reminders in one pass
//!   (system-level task, same posture as the scheduler supervisor).
//!
//! ## Claim semantics
//!
//! `mark_fired` moves `pending` → `fired` atomically (the `WHERE
//! status = 'pending'` guard makes a second claim a no-op), so a
//! crash mid-dispatch never double-fires a reminder — the same
//! claim-at-claim-time contract [`crate::schedules`] uses for cron
//! schedules. `delivered_at` is separate: a fired row is re-pushed on
//! the next browser connect until it is delivered, so a reminder that
//! came due while the tab was closed is never silently lost.
//!
//! ## Binding + timestamp rules
//!
//! Every UUID column is TEXT on both engines, so every binding goes
//! through `.to_string()` (no engine-specific UUID encoding). Every
//! timestamp is bound as a fixed-width RFC 3339 UTC string
//! (`SecondsFormat::Millis`, always `Z`): the due scan compares
//! `fire_at <= ?` lexicographically on the TEXT column, which is only
//! chronological when every value has the same shape.

use chrono::{DateTime, SecondsFormat, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewReminder, ReminderRow};

/// Maximum number of rows the activity-center list returns in one
/// pass. A user accumulates a bounded set of live reminders (they
/// fire or get cancelled), so this cap only guards a pathological
/// table.
pub const LIST_HARD_LIMIT: i64 = 200;

/// Format a timestamp as the fixed-width RFC 3339 UTC string every
/// `reminders` timestamp column stores. See the module docs for why
/// the width is fixed.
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
pub enum Reminders {
    Sqlite(sqlite::SqliteReminders),
    Postgres(postgres::PgReminders),
}

impl Reminders {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteReminders::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgReminders::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`. The returned
    /// [`ScopedReminders`] drops the `user_id` argument on its
    /// per-row methods, so a caller holding a scoped view cannot
    /// accidentally drop the `WHERE user_id = ?` filter.
    pub fn for_user(&self, user_id: Uuid) -> ScopedReminders {
        ScopedReminders {
            inner: self.clone(),
            user_id,
        }
    }

    /// Unscoped due scan for the boot supervisor: every `pending` row
    /// whose `fire_at` has passed, oldest first, capped at `cap` rows
    /// (one tick's dispatch burst).
    pub async fn due(&self, now: DateTime<Utc>, cap: i64) -> Result<Vec<ReminderRow>, Error> {
        match self {
            Reminders::Sqlite(s) => s.due(now, cap).await,
            Reminders::Postgres(s) => s.due(now, cap).await,
        }
    }

    /// Atomically claim one due row: `pending` → `fired` with
    /// `fired_at` stamped, guarded by `status = 'pending'` so a
    /// concurrent claim (or a reminder cancelled in between) returns
    /// `Ok(None)` instead of firing twice. Returns the claimed row.
    pub async fn mark_fired(
        &self,
        id: Uuid,
        fired_at: DateTime<Utc>,
    ) -> Result<Option<ReminderRow>, Error> {
        match self {
            Reminders::Sqlite(s) => s.mark_fired(id, fired_at).await,
            Reminders::Postgres(s) => s.mark_fired(id, fired_at).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedReminders {
    inner: Reminders,
    user_id: Uuid,
}

impl ScopedReminders {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// Insert one fresh `pending` reminder. The id and every timestamp
    /// are minted server-side; the caller only supplies the message
    /// and the fire time.
    pub async fn create(&self, req: NewReminder) -> Result<ReminderRow, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.create(self.user_id, req).await,
            Reminders::Postgres(s) => s.create(self.user_id, req).await,
        }
    }

    /// The user's reminders for the activity center. Cancelled rows
    /// stay hidden unless `include_cancelled` (the UI never offers a
    /// cancelled list in v1 — the flag exists for the audit/debug
    /// paths). Ordered by `fire_at` ascending.
    pub async fn list(&self, include_cancelled: bool) -> Result<Vec<ReminderRow>, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.list(self.user_id, include_cancelled).await,
            Reminders::Postgres(s) => s.list(self.user_id, include_cancelled).await,
        }
    }

    /// Cancel one `pending` reminder. Returns the affected row count:
    /// `0` covers "already fired", "already cancelled" AND "not your
    /// row" — a probing caller cannot tell the cases apart (the
    /// [`crate::memories`] cross-user pattern).
    pub async fn cancel(&self, id: Uuid) -> Result<u64, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.cancel(self.user_id, id).await,
            Reminders::Postgres(s) => s.cancel(self.user_id, id).await,
        }
    }

    /// Number of `pending` rows for the user — the per-user cap the
    /// `ReminderSource` adapter enforces on `reminder_set` (the rails
    /// against a runaway model).
    pub async fn count_pending(&self) -> Result<i64, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.count_pending(self.user_id).await,
            Reminders::Postgres(s) => s.count_pending(self.user_id).await,
        }
    }

    /// Fired-but-undelivered rows for the connect-time catch-up: the
    /// browser gets them pushed on the next `/api/events` connection
    /// so a reminder that came due while the tab was closed still
    /// surfaces.
    pub async fn undelivered(&self) -> Result<Vec<ReminderRow>, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.undelivered(self.user_id).await,
            Reminders::Postgres(s) => s.undelivered(self.user_id).await,
        }
    }

    /// Stamp `delivered_at` on one fired row (first delivery wins —
    /// the `delivered_at IS NULL` guard keeps re-connects idempotent).
    pub async fn mark_delivered(&self, id: Uuid, at: DateTime<Utc>) -> Result<u64, Error> {
        match &self.inner {
            Reminders::Sqlite(s) => s.mark_delivered(self.user_id, id, at).await,
            Reminders::Postgres(s) => s.mark_delivered(self.user_id, id, at).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewReminder, ReminderRow};

    use super::{LIST_HARD_LIMIT, fmt_ts, parse_ts};

    #[derive(Clone, Debug)]
    pub struct SqliteReminders {
        pub pool: SqlitePool,
    }

    impl SqliteReminders {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn due(&self, now: DateTime<Utc>, cap: i64) -> Result<Vec<ReminderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, message, fire_at, status, \
                        created_at, fired_at, delivered_at \
                 FROM reminders \
                 WHERE status = 'pending' AND fire_at <= ? \
                 ORDER BY fire_at ASC LIMIT ?",
            )
            .bind(fmt_ts(now))
            .bind(cap)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_sqlite).collect()
        }

        pub async fn mark_fired(
            &self,
            id: Uuid,
            fired_at: DateTime<Utc>,
        ) -> Result<Option<ReminderRow>, Error> {
            let row = sqlx::query(
                "UPDATE reminders SET status = 'fired', fired_at = ? \
                 WHERE id = ? AND status = 'pending' \
                 RETURNING id, user_id, message, fire_at, status, \
                           created_at, fired_at, delivered_at",
            )
            .bind(fmt_ts(fired_at))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(row_from_sqlite).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewReminder) -> Result<ReminderRow, Error> {
            let id = Uuid::new_v4();
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO reminders \
                    (id, user_id, message, fire_at, status, created_at) \
                 VALUES (?, ?, ?, ?, 'pending', ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.message)
            .bind(fmt_ts(req.fire_at))
            .bind(fmt_ts(now))
            .execute(&self.pool)
            .await?;
            Ok(ReminderRow {
                id,
                user_id,
                message: req.message,
                fire_at: req.fire_at,
                status: "pending".to_string(),
                created_at: now,
                fired_at: None,
                delivered_at: None,
            })
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            include_cancelled: bool,
        ) -> Result<Vec<ReminderRow>, Error> {
            let rows = if include_cancelled {
                sqlx::query(
                    "SELECT id, user_id, message, fire_at, status, \
                            created_at, fired_at, delivered_at \
                     FROM reminders WHERE user_id = ? \
                     ORDER BY fire_at ASC LIMIT ?",
                )
                .bind(user_id.to_string())
                .bind(LIST_HARD_LIMIT)
                .fetch_all(&self.pool)
                .await?
            } else {
                sqlx::query(
                    "SELECT id, user_id, message, fire_at, status, \
                            created_at, fired_at, delivered_at \
                     FROM reminders \
                     WHERE user_id = ? AND status <> 'cancelled' \
                     ORDER BY fire_at ASC LIMIT ?",
                )
                .bind(user_id.to_string())
                .bind(LIST_HARD_LIMIT)
                .fetch_all(&self.pool)
                .await?
            };
            rows.into_iter().map(row_from_sqlite).collect()
        }

        pub async fn cancel(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE reminders SET status = 'cancelled' \
                 WHERE user_id = ? AND id = ? AND status = 'pending'",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn count_pending(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS cnt FROM reminders WHERE user_id = ? AND status = 'pending'",
            )
            .bind(user_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get::<i64, _>("cnt")?)
        }

        pub async fn undelivered(&self, user_id: Uuid) -> Result<Vec<ReminderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, message, fire_at, status, \
                        created_at, fired_at, delivered_at \
                 FROM reminders \
                 WHERE user_id = ? AND status = 'fired' AND delivered_at IS NULL \
                 ORDER BY fire_at ASC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(LIST_HARD_LIMIT)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_sqlite).collect()
        }

        pub async fn mark_delivered(
            &self,
            user_id: Uuid,
            id: Uuid,
            at: DateTime<Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE reminders SET delivered_at = ? \
                 WHERE user_id = ? AND id = ? AND delivered_at IS NULL",
            )
            .bind(fmt_ts(at))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }

    fn row_from_sqlite(row: sqlx::sqlite::SqliteRow) -> Result<ReminderRow, Error> {
        Ok(ReminderRow {
            id: Uuid::parse_str(row.try_get::<String, _>("id")?.as_str())?,
            user_id: Uuid::parse_str(row.try_get::<String, _>("user_id")?.as_str())?,
            message: row.try_get("message")?,
            fire_at: parse_ts(&row.try_get::<String, _>("fire_at")?),
            status: row.try_get("status")?,
            created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
            fired_at: row
                .try_get::<Option<String>, _>("fired_at")?
                .map(|s| parse_ts(&s)),
            delivered_at: row
                .try_get::<Option<String>, _>("delivered_at")?
                .map(|s| parse_ts(&s)),
        })
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewReminder, ReminderRow};

    use super::{LIST_HARD_LIMIT, fmt_ts, parse_ts};

    #[derive(Clone, Debug)]
    pub struct PgReminders {
        pub pool: PgPool,
    }

    impl PgReminders {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn due(&self, now: DateTime<Utc>, cap: i64) -> Result<Vec<ReminderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, message, fire_at, status, \
                        created_at, fired_at, delivered_at \
                 FROM reminders \
                 WHERE status = 'pending' AND fire_at <= $1 \
                 ORDER BY fire_at ASC LIMIT $2",
            )
            .bind(fmt_ts(now))
            .bind(cap)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_pg).collect()
        }

        pub async fn mark_fired(
            &self,
            id: Uuid,
            fired_at: DateTime<Utc>,
        ) -> Result<Option<ReminderRow>, Error> {
            let row = sqlx::query(
                "UPDATE reminders SET status = 'fired', fired_at = $1 \
                 WHERE id = $2 AND status = 'pending' \
                 RETURNING id, user_id, message, fire_at, status, \
                           created_at, fired_at, delivered_at",
            )
            .bind(fmt_ts(fired_at))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(row_from_pg).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewReminder) -> Result<ReminderRow, Error> {
            let id = Uuid::new_v4();
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO reminders \
                    (id, user_id, message, fire_at, status, created_at) \
                 VALUES ($1, $2, $3, $4, 'pending', $5)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.message)
            .bind(fmt_ts(req.fire_at))
            .bind(fmt_ts(now))
            .execute(&self.pool)
            .await?;
            Ok(ReminderRow {
                id,
                user_id,
                message: req.message,
                fire_at: req.fire_at,
                status: "pending".to_string(),
                created_at: now,
                fired_at: None,
                delivered_at: None,
            })
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            include_cancelled: bool,
        ) -> Result<Vec<ReminderRow>, Error> {
            let rows = if include_cancelled {
                sqlx::query(
                    "SELECT id, user_id, message, fire_at, status, \
                            created_at, fired_at, delivered_at \
                     FROM reminders WHERE user_id = $1 \
                     ORDER BY fire_at ASC LIMIT $2",
                )
                .bind(user_id.to_string())
                .bind(LIST_HARD_LIMIT)
                .fetch_all(&self.pool)
                .await?
            } else {
                sqlx::query(
                    "SELECT id, user_id, message, fire_at, status, \
                            created_at, fired_at, delivered_at \
                     FROM reminders \
                     WHERE user_id = $1 AND status <> 'cancelled' \
                     ORDER BY fire_at ASC LIMIT $2",
                )
                .bind(user_id.to_string())
                .bind(LIST_HARD_LIMIT)
                .fetch_all(&self.pool)
                .await?
            };
            rows.into_iter().map(row_from_pg).collect()
        }

        pub async fn cancel(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE reminders SET status = 'cancelled' \
                 WHERE user_id = $1 AND id = $2 AND status = 'pending'",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn count_pending(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS cnt FROM reminders WHERE user_id = $1 AND status = 'pending'",
            )
            .bind(user_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            Ok(row.try_get::<i64, _>("cnt")?)
        }

        pub async fn undelivered(&self, user_id: Uuid) -> Result<Vec<ReminderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, message, fire_at, status, \
                        created_at, fired_at, delivered_at \
                 FROM reminders \
                 WHERE user_id = $1 AND status = 'fired' AND delivered_at IS NULL \
                 ORDER BY fire_at ASC LIMIT $2",
            )
            .bind(user_id.to_string())
            .bind(LIST_HARD_LIMIT)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_from_pg).collect()
        }

        pub async fn mark_delivered(
            &self,
            user_id: Uuid,
            id: Uuid,
            at: DateTime<Utc>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE reminders SET delivered_at = $1 \
                 WHERE user_id = $2 AND id = $3 AND delivered_at IS NULL",
            )
            .bind(fmt_ts(at))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }

    fn row_from_pg(row: sqlx::postgres::PgRow) -> Result<ReminderRow, Error> {
        Ok(ReminderRow {
            id: Uuid::parse_str(row.try_get::<String, _>("id")?.as_str())?,
            user_id: Uuid::parse_str(row.try_get::<String, _>("user_id")?.as_str())?,
            message: row.try_get("message")?,
            fire_at: parse_ts(&row.try_get::<String, _>("fire_at")?),
            status: row.try_get("status")?,
            created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
            fired_at: row
                .try_get::<Option<String>, _>("fired_at")?
                .map(|s| parse_ts(&s)),
            delivered_at: row
                .try_get::<Option<String>, _>("delivered_at")?
                .map(|s| parse_ts(&s)),
        })
    }
}
