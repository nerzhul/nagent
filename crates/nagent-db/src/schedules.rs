//! Per-user task schedules repository (plan 1796658886857 Axis 3,
//! migration 0023).
//!
//! A schedule binds one 5-field cron expression to ONE task
//! (`UNIQUE(user_id, task_id)`), never to a bare blueprint: the task
//! carries the stored `params` the run merges into the graph. Same
//! shape as [`crate::tasks`]: engine-agnostic enum + scoped view.
//!
//! `next_run_at` is stored as UTC `YYYY-MM-DD HH:MM:SS` (the same
//! shape as sqlite's `CURRENT_TIMESTAMP`) so the supervisor's
//! `next_run_at <= ?` filter is a plain lexicographic TEXT compare on
//! both engines. The server always writes it in that format.
//!
//! The supervisor-only operations ([`Schedules::due`],
//! [`Schedules::claim`], [`Schedules::mark_finished`]) live on the
//! unscoped enum: the boot supervisor is an admin-context job (like
//! the documents purge), and every row it touches is still re-scoped
//! by `user_id` when the run itself starts.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewSchedule, ScheduleRow};

/// Format used for every timestamp this module writes (`next_run_at`),
/// matching the lexicographic order of sqlite's `CURRENT_TIMESTAMP`.
pub(crate) fn fmt_ts(dt: &DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    // Accept RFC 3339 (postgres TEXT cast of CURRENT_TIMESTAMP can
    // carry a zone) and the sqlite `YYYY-MM-DD HH:MM:SS` shape.
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| Utc::now())
}

fn conflict_if_unique_violation(err: sqlx::Error, task_id: &Uuid) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("task `{task_id}` already has a schedule"));
        }
    }
    Error::Database(err)
}

#[derive(Debug, Clone)]
pub enum Schedules {
    Sqlite(sqlite::SqliteSchedules),
    Postgres(postgres::PgSchedules),
}

impl Schedules {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteSchedules::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgSchedules::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedSchedules {
        ScopedSchedules {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<ScheduleRow>, Error> {
        match self {
            Schedules::Sqlite(s) => s.list(user_id).await,
            Schedules::Postgres(p) => p.list(user_id).await,
        }
    }

    pub async fn get_by_task(
        &self,
        user_id: Uuid,
        task_id: Uuid,
    ) -> Result<Option<ScheduleRow>, Error> {
        match self {
            Schedules::Sqlite(s) => s.get_by_task(user_id, task_id).await,
            Schedules::Postgres(p) => p.get_by_task(user_id, task_id).await,
        }
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<ScheduleRow>, Error> {
        match self {
            Schedules::Sqlite(s) => s.get_by_id(id).await,
            Schedules::Postgres(p) => p.get_by_id(id).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            Schedules::Sqlite(s) => s.count(user_id).await,
            Schedules::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewSchedule) -> Result<ScheduleRow, Error> {
        match self {
            Schedules::Sqlite(s) => s.create(user_id, req).await,
            Schedules::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        task_id: Uuid,
        req: NewSchedule,
    ) -> Result<Option<ScheduleRow>, Error> {
        match self {
            Schedules::Sqlite(s) => s.update(user_id, task_id, req).await,
            Schedules::Postgres(p) => p.update(user_id, task_id, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, task_id: Uuid) -> Result<u64, Error> {
        match self {
            Schedules::Sqlite(s) => s.delete(user_id, task_id).await,
            Schedules::Postgres(p) => p.delete(user_id, task_id).await,
        }
    }

    // -- supervisor (admin context) ---------------------------------------

    /// Enabled schedules whose `next_run_at` is due at or before
    /// `now`, oldest first. Unscoped on purpose: the boot supervisor
    /// iterates across users, exactly like the documents purge job.
    pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<ScheduleRow>, Error> {
        match self {
            Schedules::Sqlite(s) => s.due(now, limit).await,
            Schedules::Postgres(p) => p.due(now, limit).await,
        }
    }

    /// Advance `next_run_at` at claim time so a long-running (or
    /// crashed) run is never re-triggered by the next tick.
    pub async fn claim(&self, id: Uuid, next_run_at: DateTime<Utc>) -> Result<u64, Error> {
        match self {
            Schedules::Sqlite(s) => s.claim(id, next_run_at).await,
            Schedules::Postgres(p) => p.claim(id, next_run_at).await,
        }
    }

    /// Record the finished run on the schedule row (`last_run_at` +
    /// `last_run_id`); `ON DELETE SET NULL` keeps the run row when the
    /// schedule is later deleted.
    pub async fn mark_finished(&self, user_id: Uuid, id: Uuid, run_id: Uuid) -> Result<u64, Error> {
        match self {
            Schedules::Sqlite(s) => s.mark_finished(user_id, id, run_id).await,
            Schedules::Postgres(p) => p.mark_finished(user_id, id, run_id).await,
        }
    }
}

/// Per-user scoped view over [`Schedules`].
#[derive(Debug, Clone)]
pub struct ScopedSchedules {
    inner: Schedules,
    user_id: Uuid,
}

impl ScopedSchedules {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<ScheduleRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get_by_task(&self, task_id: Uuid) -> Result<Option<ScheduleRow>, Error> {
        self.inner.get_by_task(self.user_id, task_id).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewSchedule) -> Result<ScheduleRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        task_id: Uuid,
        req: NewSchedule,
    ) -> Result<Option<ScheduleRow>, Error> {
        self.inner.update(self.user_id, task_id, req).await
    }

    pub async fn delete(&self, task_id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, task_id).await
    }
}

fn row_to_schedule_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<ScheduleRow, Error> {
    use sqlx::Row;
    Ok(ScheduleRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        cron: row.try_get("cron")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        autonomy: row.try_get("autonomy")?,
        report: row.try_get("report")?,
        next_run_at: parse_ts(&row.try_get::<String, _>("next_run_at")?),
        last_run_at: row
            .try_get::<Option<String>, _>("last_run_at")?
            .map(|s| parse_ts(&s)),
        last_run_id: row
            .try_get::<Option<String>, _>("last_run_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_schedule_pg(row: &sqlx::postgres::PgRow) -> Result<ScheduleRow, Error> {
    use sqlx::Row;
    Ok(ScheduleRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        cron: row.try_get("cron")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        autonomy: row.try_get("autonomy")?,
        report: row.try_get("report")?,
        next_run_at: parse_ts(&row.try_get::<String, _>("next_run_at")?),
        last_run_at: row
            .try_get::<Option<String>, _>("last_run_at")?
            .map(|s| parse_ts(&s)),
        last_run_id: row
            .try_get::<Option<String>, _>("last_run_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewSchedule, ScheduleRow};

    use super::{conflict_if_unique_violation, fmt_ts, row_to_schedule_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteSchedules {
        pub pool: SqlitePool,
    }

    impl SqliteSchedules {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<ScheduleRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE user_id = ? \
                 ORDER BY created_at ASC, id ASC"
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_schedule_sqlite).collect()
        }

        pub async fn get_by_task(
            &self,
            user_id: Uuid,
            task_id: Uuid,
        ) -> Result<Option<ScheduleRow>, Error> {
            let row = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE user_id = ? AND task_id = ?"
            )
            .bind(user_id.to_string())
            .bind(task_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_schedule_sqlite).transpose()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<ScheduleRow>, Error> {
            let row = sqlx::query("SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_schedule_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM schedules WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSchedule) -> Result<ScheduleRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO schedules (id, user_id, task_id, cron, enabled, autonomy, report, next_run_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.task_id.to_string())
            .bind(&req.cron)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(&req.autonomy)
            .bind(&req.report)
            .bind(fmt_ts(&req.next_run_at))
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.task_id))?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("schedules row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            req: NewSchedule,
        ) -> Result<Option<ScheduleRow>, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET cron = ?, enabled = ?, autonomy = ?, report = ?, \
                 next_run_at = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND task_id = ?",
            )
            .bind(&req.cron)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(&req.autonomy)
            .bind(&req.report)
            .bind(fmt_ts(&req.next_run_at))
            .bind(user_id.to_string())
            .bind(task_id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_task(user_id, task_id).await
        }

        pub async fn delete(&self, user_id: Uuid, task_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM schedules WHERE user_id = ? AND task_id = ?")
                .bind(user_id.to_string())
                .bind(task_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<ScheduleRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules \
                 WHERE enabled = 1 AND next_run_at <= ? \
                 ORDER BY next_run_at ASC, id ASC LIMIT ?"
            )
            .bind(fmt_ts(&now))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_schedule_sqlite).collect()
        }

        pub async fn claim(&self, id: Uuid, next_run_at: DateTime<Utc>) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET next_run_at = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ? AND enabled = 1",
            )
            .bind(fmt_ts(&next_run_at))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn mark_finished(
            &self,
            user_id: Uuid,
            id: Uuid,
            run_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET last_run_at = CURRENT_TIMESTAMP, last_run_id = ?, \
                 updated_at = CURRENT_TIMESTAMP WHERE user_id = ? AND id = ?",
            )
            .bind(run_id.to_string())
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewSchedule, ScheduleRow};

    use super::{conflict_if_unique_violation, fmt_ts, row_to_schedule_pg};

    #[derive(Clone, Debug)]
    pub struct PgSchedules {
        pub pool: PgPool,
    }

    impl PgSchedules {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<ScheduleRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE user_id = $1 \
                 ORDER BY created_at ASC, id ASC"
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_schedule_pg).collect()
        }

        pub async fn get_by_task(
            &self,
            user_id: Uuid,
            task_id: Uuid,
        ) -> Result<Option<ScheduleRow>, Error> {
            let row = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE user_id = $1 AND task_id = $2"
            )
            .bind(user_id.to_string())
            .bind(task_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_schedule_pg).transpose()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<ScheduleRow>, Error> {
            let row = sqlx::query("SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules WHERE id = $1")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_schedule_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM schedules WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSchedule) -> Result<ScheduleRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO schedules (id, user_id, task_id, cron, enabled, autonomy, report, next_run_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.task_id.to_string())
            .bind(&req.cron)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(&req.autonomy)
            .bind(&req.report)
            .bind(fmt_ts(&req.next_run_at))
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.task_id))?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("schedules row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            req: NewSchedule,
        ) -> Result<Option<ScheduleRow>, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET cron = $1, enabled = $2, autonomy = $3, report = $4, \
                 next_run_at = $5, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $6 AND task_id = $7",
            )
            .bind(&req.cron)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(&req.autonomy)
            .bind(&req.report)
            .bind(fmt_ts(&req.next_run_at))
            .bind(user_id.to_string())
            .bind(task_id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_task(user_id, task_id).await
        }

        pub async fn delete(&self, user_id: Uuid, task_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM schedules WHERE user_id = $1 AND task_id = $2")
                .bind(user_id.to_string())
                .bind(task_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<ScheduleRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, user_id, task_id, cron, enabled, autonomy, report, next_run_at, last_run_at, last_run_id, created_at, updated_at FROM schedules \
                 WHERE enabled = 1 AND next_run_at <= $1 \
                 ORDER BY next_run_at ASC, id ASC LIMIT $2"
            )
            .bind(fmt_ts(&now))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_schedule_pg).collect()
        }

        pub async fn claim(&self, id: Uuid, next_run_at: DateTime<Utc>) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET next_run_at = $1, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = $2 AND enabled = 1",
            )
            .bind(fmt_ts(&next_run_at))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn mark_finished(
            &self,
            user_id: Uuid,
            id: Uuid,
            run_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE schedules SET last_run_at = CURRENT_TIMESTAMP, last_run_id = $1, \
                 updated_at = CURRENT_TIMESTAMP WHERE user_id = $2 AND id = $3",
            )
            .bind(run_id.to_string())
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
