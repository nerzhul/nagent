//! Per-user polling monitors repository (plan 1797490828000, P1-4,
//! migration 0047).
//!
//! A monitor is the change-based sibling of [`crate::schedules`]:
//! instead of a cron `next_run_at`, it carries a persisted `cursor`
//! (JSON) and a fixed `interval_secs`. The `monitors::supervisor`
//! claims due monitors by advancing `next_check_at` at claim time (same
//! crash-safe contract as the scheduler), polls through the existing
//! `GithubClient` (L2 ETag cache), and launches the bound task's run
//! when the cursor advances. First check seeds the cursor without
//! triggering.
//!
//! Same shape as [`crate::schedules`]: engine-agnostic enum + scoped
//! view. The supervisor-only operations ([`Monitors::due`],
//! [`Monitors::claim`], [`Monitors::record_check`]) live on the unscoped
//! enum: the boot supervisor is an admin-context job.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{MonitorRow, NewMonitor};

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| Utc::now())
}

/// Format used for every timestamp this module writes (`next_check_at`),
/// matching the lexicographic order of sqlite's `CURRENT_TIMESTAMP`.
pub(crate) fn fmt_ts(dt: &DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("a monitor named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

// Shared column list for the SELECT queries below. sqlx 0.9 only
// accepts `&'static str` query strings (`SqlSafeStr`); these are built
// with `format!` around this constant and wrapped in `AssertSqlSafe` —
// the SQL text is static and every dynamic value is a bind parameter,
// so there is no injection surface (same pattern as `memories.rs`).
const COLS: &str = "id, user_id, name, kind, repo, interval_secs, cursor, enabled, task_id, \
                    next_check_at, last_checked_at, last_run_id, created_at, updated_at";

fn row_to_monitor_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<MonitorRow, Error> {
    use sqlx::Row;
    Ok(MonitorRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        repo: row.try_get("repo")?,
        interval_secs: row.try_get("interval_secs")?,
        cursor: row.try_get("cursor")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        next_check_at: parse_ts(&row.try_get::<String, _>("next_check_at")?),
        last_checked_at: row
            .try_get::<Option<String>, _>("last_checked_at")?
            .map(|s| parse_ts(&s)),
        last_run_id: row
            .try_get::<Option<String>, _>("last_run_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_monitor_pg(row: &sqlx::postgres::PgRow) -> Result<MonitorRow, Error> {
    use sqlx::Row;
    Ok(MonitorRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        repo: row.try_get("repo")?,
        interval_secs: row.try_get("interval_secs")?,
        cursor: row.try_get("cursor")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        next_check_at: parse_ts(&row.try_get::<String, _>("next_check_at")?),
        last_checked_at: row
            .try_get::<Option<String>, _>("last_checked_at")?
            .map(|s| parse_ts(&s)),
        last_run_id: row
            .try_get::<Option<String>, _>("last_run_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

#[derive(Debug, Clone)]
pub enum Monitors {
    Sqlite(sqlite::SqliteMonitors),
    Postgres(postgres::PgMonitors),
}

impl Monitors {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteMonitors::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgMonitors::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedMonitors {
        ScopedMonitors {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<MonitorRow>, Error> {
        match self {
            Monitors::Sqlite(s) => s.list(user_id).await,
            Monitors::Postgres(p) => p.list(user_id).await,
        }
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<MonitorRow>, Error> {
        match self {
            Monitors::Sqlite(s) => s.get_by_id(id).await,
            Monitors::Postgres(p) => p.get_by_id(id).await,
        }
    }

    pub async fn get_by_name(
        &self,
        user_id: Uuid,
        name: &str,
    ) -> Result<Option<MonitorRow>, Error> {
        match self {
            Monitors::Sqlite(s) => s.get_by_name(user_id, name).await,
            Monitors::Postgres(p) => p.get_by_name(user_id, name).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            Monitors::Sqlite(s) => s.count(user_id).await,
            Monitors::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewMonitor) -> Result<MonitorRow, Error> {
        match self {
            Monitors::Sqlite(s) => s.create(user_id, req).await,
            Monitors::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        id: Uuid,
        req: NewMonitor,
    ) -> Result<Option<MonitorRow>, Error> {
        match self {
            Monitors::Sqlite(s) => s.update(user_id, id, req).await,
            Monitors::Postgres(p) => p.update(user_id, id, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            Monitors::Sqlite(s) => s.delete(user_id, id).await,
            Monitors::Postgres(p) => p.delete(user_id, id).await,
        }
    }

    /// Enabled monitors whose `next_check_at` is due at or before
    /// `now`, oldest first. Unscoped on purpose: the boot supervisor
    /// iterates across users.
    pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<MonitorRow>, Error> {
        match self {
            Monitors::Sqlite(s) => s.due(now, limit).await,
            Monitors::Postgres(p) => p.due(now, limit).await,
        }
    }

    /// Advance `next_check_at` at claim time so a long-running (or
    /// crashed) poll is never re-triggered by the next tick.
    pub async fn claim(&self, id: Uuid, next_check_at: DateTime<Utc>) -> Result<u64, Error> {
        match self {
            Monitors::Sqlite(s) => s.claim(id, next_check_at).await,
            Monitors::Postgres(p) => p.claim(id, next_check_at).await,
        }
    }

    /// Record one poll: stamp `last_checked_at`, optionally advance the
    /// cursor (`None` keeps the stored one) and optionally link the run
    /// the poll launched (`None` keeps the previous `last_run_id`).
    pub async fn record_check(
        &self,
        id: Uuid,
        cursor: Option<&str>,
        run_id: Option<Uuid>,
    ) -> Result<u64, Error> {
        match self {
            Monitors::Sqlite(s) => s.record_check(id, cursor, run_id).await,
            Monitors::Postgres(p) => p.record_check(id, cursor, run_id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedMonitors {
    inner: Monitors,
    user_id: Uuid,
}

impl ScopedMonitors {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<MonitorRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get_by_name(&self, name: &str) -> Result<Option<MonitorRow>, Error> {
        self.inner.get_by_name(self.user_id, name).await
    }

    /// Fetch one monitor by id, scoped to this user (`None` for a
    /// foreign or missing id — an indistinguishable 404 at the route).
    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<MonitorRow>, Error> {
        Ok(self
            .inner
            .get_by_id(id)
            .await?
            .filter(|r| r.user_id == self.user_id))
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewMonitor) -> Result<MonitorRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(&self, id: Uuid, req: NewMonitor) -> Result<Option<MonitorRow>, Error> {
        self.inner.update(self.user_id, id, req).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, id).await
    }
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{MonitorRow, NewMonitor};

    use super::{COLS, conflict_if_unique_violation, fmt_ts, row_to_monitor_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteMonitors {
        pub pool: SqlitePool,
    }

    impl SqliteMonitors {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<MonitorRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM monitors WHERE user_id = ? ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_monitor_sqlite).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<MonitorRow>, Error> {
            let sql = format!("SELECT {COLS} FROM monitors WHERE id = ?");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_monitor_sqlite).transpose()
        }

        pub async fn get_by_name(
            &self,
            user_id: Uuid,
            name: &str,
        ) -> Result<Option<MonitorRow>, Error> {
            let sql = format!("SELECT {COLS} FROM monitors WHERE user_id = ? AND name = ?");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_monitor_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM monitors WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewMonitor) -> Result<MonitorRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO monitors (id, user_id, name, kind, repo, interval_secs, cursor, enabled, task_id, next_check_at) \
                 VALUES (?, ?, ?, ?, ?, ?, '{}', ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.repo)
            .bind(req.interval_secs)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(req.task_id.to_string())
            .bind(fmt_ts(&req.next_check_at))
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("monitors row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: NewMonitor,
        ) -> Result<Option<MonitorRow>, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET name = ?, kind = ?, repo = ?, interval_secs = ?, enabled = ?, \
                 task_id = ?, next_check_at = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.repo)
            .bind(req.interval_secs)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(req.task_id.to_string())
            .bind(fmt_ts(&req.next_check_at))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_id(id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM monitors WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<MonitorRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM monitors \
                 WHERE enabled = 1 AND next_check_at <= ? \
                 ORDER BY next_check_at ASC, id ASC LIMIT ?"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(fmt_ts(&now))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_monitor_sqlite).collect()
        }

        pub async fn claim(&self, id: Uuid, next_check_at: DateTime<Utc>) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET next_check_at = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ? AND enabled = 1",
            )
            .bind(fmt_ts(&next_check_at))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn record_check(
            &self,
            id: Uuid,
            cursor: Option<&str>,
            run_id: Option<Uuid>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET \
                   last_checked_at = CURRENT_TIMESTAMP, \
                   cursor = COALESCE(?, cursor), \
                   last_run_id = COALESCE(?, last_run_id), \
                   updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ?",
            )
            .bind(cursor)
            .bind(run_id.map(|u| u.to_string()))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{MonitorRow, NewMonitor};

    use super::{COLS, conflict_if_unique_violation, fmt_ts, row_to_monitor_pg};

    #[derive(Clone, Debug)]
    pub struct PgMonitors {
        pub pool: PgPool,
    }

    impl PgMonitors {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<MonitorRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM monitors WHERE user_id = $1 ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_monitor_pg).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<MonitorRow>, Error> {
            let sql = format!("SELECT {COLS} FROM monitors WHERE id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_monitor_pg).transpose()
        }

        pub async fn get_by_name(
            &self,
            user_id: Uuid,
            name: &str,
        ) -> Result<Option<MonitorRow>, Error> {
            let sql = format!("SELECT {COLS} FROM monitors WHERE user_id = $1 AND name = $2");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_monitor_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM monitors WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewMonitor) -> Result<MonitorRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO monitors (id, user_id, name, kind, repo, interval_secs, cursor, enabled, task_id, next_check_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, '{}', $7, $8, $9)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.repo)
            .bind(req.interval_secs)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(req.task_id.to_string())
            .bind(fmt_ts(&req.next_check_at))
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("monitors row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: NewMonitor,
        ) -> Result<Option<MonitorRow>, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET name = $1, kind = $2, repo = $3, interval_secs = $4, enabled = $5, \
                 task_id = $6, next_check_at = $7, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $8 AND id = $9",
            )
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.repo)
            .bind(req.interval_secs)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(req.task_id.to_string())
            .bind(fmt_ts(&req.next_check_at))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_id(id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM monitors WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn due(&self, now: DateTime<Utc>, limit: i64) -> Result<Vec<MonitorRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM monitors \
                 WHERE enabled = 1 AND next_check_at <= $1 \
                 ORDER BY next_check_at ASC, id ASC LIMIT $2"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(fmt_ts(&now))
                .bind(limit)
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_monitor_pg).collect()
        }

        pub async fn claim(&self, id: Uuid, next_check_at: DateTime<Utc>) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET next_check_at = $1, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = $2 AND enabled = 1",
            )
            .bind(fmt_ts(&next_check_at))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn record_check(
            &self,
            id: Uuid,
            cursor: Option<&str>,
            run_id: Option<Uuid>,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE monitors SET \
                   last_checked_at = CURRENT_TIMESTAMP, \
                   cursor = COALESCE($1, cursor), \
                   last_run_id = COALESCE($2, last_run_id), \
                   updated_at = CURRENT_TIMESTAMP \
                 WHERE id = $3",
            )
            .bind(cursor)
            .bind(run_id.map(|u| u.to_string()))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }
}
