//! Per-user webhook bindings repository (plan 1797490828000, P1-4,
//! migration 0046).
//!
//! A binding maps one inbound delivery shape — `(source, repo, event)`
//! — to ONE task (`UNIQUE(user_id, source, repo, event)`): the task the
//! drain launches when a matching `webhook_events` row is claimed. Same
//! shape as [`crate::schedules`]: engine-agnostic enum + scoped view.
//! `repo` is `owner/repo` or the `*` wildcard (any repo attributed to
//! the user); `event` is an event name or `*`.
//!
//! The drain-only lookup ([`WebhookBindings::find_match`]) lives on the
//! unscoped enum: the boot drain supervisor is an admin-context job
//! (like the scheduler's), and every row it touches is still re-scoped
//! by `user_id` when the run itself starts.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewWebhookBinding, WebhookBindingRow};

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| Utc::now())
}

fn conflict_if_unique_violation(err: sqlx::Error) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(
                "a binding already exists for this (repo, event) pair".to_string(),
            );
        }
    }
    Error::Database(err)
}

const COLS: &str = "id, user_id, source, repo, event, task_id, enabled, created_at, updated_at";

fn row_to_binding_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<WebhookBindingRow, Error> {
    use sqlx::Row;
    Ok(WebhookBindingRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        source: row.try_get("source")?,
        repo: row.try_get("repo")?,
        event: row.try_get("event")?,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_binding_pg(row: &sqlx::postgres::PgRow) -> Result<WebhookBindingRow, Error> {
    use sqlx::Row;
    Ok(WebhookBindingRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        source: row.try_get("source")?,
        repo: row.try_get("repo")?,
        event: row.try_get("event")?,
        task_id: Uuid::parse_str(&row.try_get::<String, _>("task_id")?)?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

#[derive(Debug, Clone)]
pub enum WebhookBindings {
    Sqlite(sqlite::SqliteWebhookBindings),
    Postgres(postgres::PgWebhookBindings),
}

impl WebhookBindings {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteWebhookBindings::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgWebhookBindings::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedWebhookBindings {
        ScopedWebhookBindings {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<WebhookBindingRow>, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.list(user_id).await,
            WebhookBindings::Postgres(p) => p.list(user_id).await,
        }
    }

    pub async fn list_for_task(
        &self,
        user_id: Uuid,
        task_id: Uuid,
    ) -> Result<Vec<WebhookBindingRow>, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.list_for_task(user_id, task_id).await,
            WebhookBindings::Postgres(p) => p.list_for_task(user_id, task_id).await,
        }
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<WebhookBindingRow>, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.get_by_id(id).await,
            WebhookBindings::Postgres(p) => p.get_by_id(id).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.count(user_id).await,
            WebhookBindings::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(
        &self,
        user_id: Uuid,
        req: NewWebhookBinding,
    ) -> Result<WebhookBindingRow, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.create(user_id, req).await,
            WebhookBindings::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        id: Uuid,
        req: NewWebhookBinding,
    ) -> Result<Option<WebhookBindingRow>, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.update(user_id, id, req).await,
            WebhookBindings::Postgres(p) => p.update(user_id, id, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.delete(user_id, id).await,
            WebhookBindings::Postgres(p) => p.delete(user_id, id).await,
        }
    }

    /// The drain lookup: the most specific ENABLED binding of `user_id`
    /// matching `(source, repo, event)`, with `*` wildcards on either
    /// axis. Specificity rank (higher wins): exact repo + exact event,
    /// then exact repo + `*` event, then `*` repo + exact event, then
    /// `*` + `*`; ties break on `created_at` (oldest first) for
    /// determinism. Unscoped on purpose: the drain supervisor iterates
    /// across users.
    pub async fn find_match(
        &self,
        user_id: Uuid,
        source: &str,
        repo: &str,
        event: &str,
    ) -> Result<Option<WebhookBindingRow>, Error> {
        match self {
            WebhookBindings::Sqlite(s) => s.find_match(user_id, source, repo, event).await,
            WebhookBindings::Postgres(p) => p.find_match(user_id, source, repo, event).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedWebhookBindings {
    inner: WebhookBindings,
    user_id: Uuid,
}

impl ScopedWebhookBindings {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<WebhookBindingRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn list_for_task(&self, task_id: Uuid) -> Result<Vec<WebhookBindingRow>, Error> {
        self.inner.list_for_task(self.user_id, task_id).await
    }

    /// Fetch one binding by id, scoped to this user (`None` for a
    /// foreign or missing id — an indistinguishable 404 at the route).
    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<WebhookBindingRow>, Error> {
        Ok(self
            .inner
            .get_by_id(id)
            .await?
            .filter(|r| r.user_id == self.user_id))
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewWebhookBinding) -> Result<WebhookBindingRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        id: Uuid,
        req: NewWebhookBinding,
    ) -> Result<Option<WebhookBindingRow>, Error> {
        self.inner.update(self.user_id, id, req).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, id).await
    }
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewWebhookBinding, WebhookBindingRow};

    use super::{COLS, conflict_if_unique_violation, row_to_binding_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteWebhookBindings {
        pub pool: SqlitePool,
    }

    impl SqliteWebhookBindings {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings WHERE user_id = ? ORDER BY created_at ASC, id ASC"
            );
            // sqlx 0.9 requires a `SqlSafeStr` query string; `COLS` is a
            // compile-time constant and every dynamic value is a bind
            // parameter, so opt out of the static-literal check.
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_binding_sqlite).collect()
        }

        pub async fn list_for_task(
            &self,
            user_id: Uuid,
            task_id: Uuid,
        ) -> Result<Vec<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings WHERE user_id = ? AND task_id = ? ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(task_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_binding_sqlite).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<WebhookBindingRow>, Error> {
            let sql = format!("SELECT {COLS} FROM webhook_bindings WHERE id = ?");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_binding_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM webhook_bindings WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewWebhookBinding,
        ) -> Result<WebhookBindingRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO webhook_bindings (id, user_id, source, repo, event, task_id, enabled) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.source)
            .bind(&req.repo)
            .bind(&req.event)
            .bind(req.task_id.to_string())
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            debug_assert!(res.rows_affected() == 1);
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("webhook_bindings row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: NewWebhookBinding,
        ) -> Result<Option<WebhookBindingRow>, Error> {
            let res = sqlx::query(
                "UPDATE webhook_bindings SET source = ?, repo = ?, event = ?, task_id = ?, \
                 enabled = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(&req.source)
            .bind(&req.repo)
            .bind(&req.event)
            .bind(req.task_id.to_string())
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_id(id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM webhook_bindings WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn find_match(
            &self,
            user_id: Uuid,
            source: &str,
            repo: &str,
            event: &str,
        ) -> Result<Option<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings \
                 WHERE user_id = ? AND source = ? AND enabled = 1 \
                   AND (repo = ? OR repo = '*') AND (event = ? OR event = '*') \
                 ORDER BY (CASE WHEN repo = ? THEN 1 ELSE 0 END) + (CASE WHEN event = ? THEN 1 ELSE 0 END) DESC, \
                          created_at ASC, id ASC \
                 LIMIT 1"
            );
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(source)
                .bind(repo)
                .bind(event)
                .bind(repo)
                .bind(event)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_binding_sqlite).transpose()
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewWebhookBinding, WebhookBindingRow};

    use super::{COLS, conflict_if_unique_violation, row_to_binding_pg};

    #[derive(Clone, Debug)]
    pub struct PgWebhookBindings {
        pub pool: PgPool,
    }

    impl PgWebhookBindings {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings WHERE user_id = $1 ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_binding_pg).collect()
        }

        pub async fn list_for_task(
            &self,
            user_id: Uuid,
            task_id: Uuid,
        ) -> Result<Vec<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings WHERE user_id = $1 AND task_id = $2 ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(task_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_binding_pg).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<WebhookBindingRow>, Error> {
            let sql = format!("SELECT {COLS} FROM webhook_bindings WHERE id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_binding_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM webhook_bindings WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewWebhookBinding,
        ) -> Result<WebhookBindingRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO webhook_bindings (id, user_id, source, repo, event, task_id, enabled) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.source)
            .bind(&req.repo)
            .bind(&req.event)
            .bind(req.task_id.to_string())
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            debug_assert!(res.rows_affected() == 1);
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("webhook_bindings row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            id: Uuid,
            req: NewWebhookBinding,
        ) -> Result<Option<WebhookBindingRow>, Error> {
            let res = sqlx::query(
                "UPDATE webhook_bindings SET source = $1, repo = $2, event = $3, task_id = $4, \
                 enabled = $5, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $6 AND id = $7",
            )
            .bind(&req.source)
            .bind(&req.repo)
            .bind(&req.event)
            .bind(req.task_id.to_string())
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get_by_id(id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM webhook_bindings WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn find_match(
            &self,
            user_id: Uuid,
            source: &str,
            repo: &str,
            event: &str,
        ) -> Result<Option<WebhookBindingRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM webhook_bindings \
                 WHERE user_id = $1 AND source = $2 AND enabled = 1 \
                   AND (repo = $3 OR repo = '*') AND (event = $4 OR event = '*') \
                 ORDER BY (CASE WHEN repo = $3 THEN 1 ELSE 0 END) + (CASE WHEN event = $4 THEN 1 ELSE 0 END) DESC, \
                          created_at ASC, id ASC \
                 LIMIT 1"
            );
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(source)
                .bind(repo)
                .bind(event)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_binding_pg).transpose()
        }
    }
}
