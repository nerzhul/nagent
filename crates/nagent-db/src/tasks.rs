//! Per-user tasks repository (plan 1796228370881, migration 0020;
//! `params` column added in migration 0021).
//!
//! A task is a named reference to one blueprint plus the stored values
//! (`params`, JSON `{node_id: {field: value}}`) for the blueprint's
//! `input.*` nodes, reused on every run. Same shape as
//! [`crate::mcp_servers`]: engine-agnostic enum + scoped view.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewTask, TaskRow};

fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("a task named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

#[derive(Debug, Clone)]
pub enum Tasks {
    Sqlite(sqlite::SqliteTasks),
    Postgres(postgres::PgTasks),
}

impl Tasks {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteTasks::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgTasks::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedTasks {
        ScopedTasks {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<TaskRow>, Error> {
        match self {
            Tasks::Sqlite(s) => s.list(user_id).await,
            Tasks::Postgres(p) => p.list(user_id).await,
        }
    }

    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<TaskRow>, Error> {
        match self {
            Tasks::Sqlite(s) => s.get(user_id, name).await,
            Tasks::Postgres(p) => p.get(user_id, name).await,
        }
    }

    /// Look up a task by id, still scoped to `user_id` (the scheduler
    /// resolves schedule → task_id → task inside the owner's scope).
    pub async fn get_by_id(&self, user_id: Uuid, id: Uuid) -> Result<Option<TaskRow>, Error> {
        match self {
            Tasks::Sqlite(s) => s.get_by_id(user_id, id).await,
            Tasks::Postgres(p) => p.get_by_id(user_id, id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewTask) -> Result<TaskRow, Error> {
        match self {
            Tasks::Sqlite(s) => s.create(user_id, req).await,
            Tasks::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewTask,
    ) -> Result<Option<TaskRow>, Error> {
        match self {
            Tasks::Sqlite(s) => s.update(user_id, name, req).await,
            Tasks::Postgres(p) => p.update(user_id, name, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            Tasks::Sqlite(s) => s.delete(user_id, name).await,
            Tasks::Postgres(p) => p.delete(user_id, name).await,
        }
    }

    /// Overwrite the `params` JSON of one task (used when the
    /// blueprint drops input nodes and the stored values must be
    /// pruned). Returns rows affected.
    pub async fn set_params(&self, user_id: Uuid, name: &str, params: &str) -> Result<u64, Error> {
        match self {
            Tasks::Sqlite(s) => s.set_params(user_id, name, params).await,
            Tasks::Postgres(p) => p.set_params(user_id, name, params).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedTasks {
    inner: Tasks,
    user_id: Uuid,
}

impl ScopedTasks {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<TaskRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<TaskRow>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<TaskRow>, Error> {
        self.inner.get_by_id(self.user_id, id).await
    }

    pub async fn create(&self, req: NewTask) -> Result<TaskRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(&self, name: &str, req: NewTask) -> Result<Option<TaskRow>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }

    pub async fn set_params(&self, name: &str, params: &str) -> Result<u64, Error> {
        self.inner.set_params(self.user_id, name, params).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<TaskRow, Error> {
    use sqlx::Row;
    Ok(TaskRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        blueprint_id: Uuid::parse_str(&row.try_get::<String, _>("blueprint_id")?)?,
        params: row
            .try_get::<String, _>("params")
            .unwrap_or_else(|_| "{}".to_string()),
        sandbox_id: row
            .try_get::<Option<String>, _>("sandbox_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(&s).ok()),
        require_green_ci: row.try_get::<i64, _>("require_green_ci")? != 0,
        position: row.try_get::<i64, _>("position")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<TaskRow, Error> {
    use sqlx::Row;
    Ok(TaskRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        blueprint_id: Uuid::parse_str(&row.try_get::<String, _>("blueprint_id")?)?,
        params: row
            .try_get::<String, _>("params")
            .unwrap_or_else(|_| "{}".to_string()),
        sandbox_id: row
            .try_get::<Option<String>, _>("sandbox_id")
            .ok()
            .flatten()
            .and_then(|s| Uuid::parse_str(&s).ok()),
        require_green_ci: row.try_get::<i64, _>("require_green_ci")? != 0,
        position: row.try_get::<i64, _>("position")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now())
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewTask, TaskRow};

    use super::{conflict_if_unique_violation, row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteTasks {
        pub pool: SqlitePool,
    }

    impl SqliteTasks {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<TaskRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = ? ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<TaskRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn get_by_id(&self, user_id: Uuid, id: Uuid) -> Result<Option<TaskRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewTask) -> Result<TaskRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO tasks (id, user_id, name, blueprint_id, params, sandbox_id, require_green_ci, position) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, COALESCE((SELECT MAX(position) + 1 FROM tasks WHERE user_id = ?), 0))",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(req.blueprint_id.to_string())
            .bind(&req.params)
            .bind(req.sandbox_id.map(|s| s.to_string()))
            .bind(req.require_green_ci as i64)
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a task named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("tasks row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewTask,
        ) -> Result<Option<TaskRow>, Error> {
            let res = sqlx::query(
                "UPDATE tasks SET name = ?, blueprint_id = ?, params = ?, sandbox_id = ?, require_green_ci = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(req.blueprint_id.to_string())
            .bind(&req.params)
            .bind(req.sandbox_id.map(|s| s.to_string()))
            .bind(req.require_green_ci as i64)
            .bind(user_id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, &req.name).await
        }

        pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM tasks WHERE user_id = ? AND name = ?")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn set_params(
            &self,
            user_id: Uuid,
            name: &str,
            params: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE tasks SET params = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(params)
            .bind(user_id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewTask, TaskRow};

    use super::{conflict_if_unique_violation, row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgTasks {
        pub pool: PgPool,
    }

    impl PgTasks {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<TaskRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = $1 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<TaskRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn get_by_id(&self, user_id: Uuid, id: Uuid) -> Result<Option<TaskRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, blueprint_id, params, sandbox_id, require_green_ci, position, created_at, updated_at FROM tasks \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewTask) -> Result<TaskRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO tasks (id, user_id, name, blueprint_id, params, sandbox_id, require_green_ci, position) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, COALESCE((SELECT MAX(position) + 1 FROM tasks WHERE user_id = $8), 0))",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(req.blueprint_id.to_string())
            .bind(&req.params)
            .bind(req.sandbox_id.map(|s| s.to_string()))
            .bind(req.require_green_ci as i64)
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a task named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("tasks row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewTask,
        ) -> Result<Option<TaskRow>, Error> {
            let res = sqlx::query(
                "UPDATE tasks SET name = $1, blueprint_id = $2, params = $3, sandbox_id = $4, require_green_ci = $5, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $6 AND name = $7",
            )
            .bind(&req.name)
            .bind(req.blueprint_id.to_string())
            .bind(&req.params)
            .bind(req.sandbox_id.map(|s| s.to_string()))
            .bind(req.require_green_ci as i64)
            .bind(user_id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, &req.name).await
        }

        pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM tasks WHERE user_id = $1 AND name = $2")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn set_params(
            &self,
            user_id: Uuid,
            name: &str,
            params: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE tasks SET params = $1, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $2 AND name = $3",
            )
            .bind(params)
            .bind(user_id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
