//! Per-user blueprint pipelines + run history repository (plan
//! 1796228370881).
//!
//! Mirrors [`crate::mcp_servers`] in shape: an engine-agnostic
//! [`Blueprints`] enum that owns the per-engine SQL, and a
//! [`ScopedBlueprints`] view that drops the `user_id` argument from
//! its per-row methods so a route handler holding a scoped view
//! cannot accidentally touch another user's rows.
//!
//! `graph` is user-authored JSON stored plaintext (instructions, not
//! credentials). Run `result` payloads can contain PR/story content,
//! so they are only ever read back by the owner through the API —
//! never written to logs or audit rows (AGENTS.md §6).

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{BlueprintRow, BlueprintRunRow, NewBlueprint, NewBlueprintRun, RecentRunRow};

fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("a blueprint named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

pub const MAX_GRAPH_BYTES: usize = 256 * 1024;

pub const MAX_RUN_RESULT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub enum Blueprints {
    Sqlite(sqlite::SqliteBlueprints),
    Postgres(postgres::PgBlueprints),
}

impl Blueprints {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteBlueprints::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgBlueprints::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedBlueprints {
        ScopedBlueprints {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<BlueprintRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.list(user_id).await,
            Blueprints::Postgres(p) => p.list(user_id).await,
        }
    }

    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<BlueprintRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.get(user_id, name).await,
            Blueprints::Postgres(p) => p.get(user_id, name).await,
        }
    }

    pub async fn get_by_id(&self, user_id: Uuid, id: Uuid) -> Result<Option<BlueprintRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.get_by_id(user_id, id).await,
            Blueprints::Postgres(p) => p.get_by_id(user_id, id).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            Blueprints::Sqlite(s) => s.count(user_id).await,
            Blueprints::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewBlueprint) -> Result<BlueprintRow, Error> {
        match self {
            Blueprints::Sqlite(s) => s.create(user_id, req).await,
            Blueprints::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewBlueprint,
    ) -> Result<Option<BlueprintRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.update(user_id, name, req).await,
            Blueprints::Postgres(p) => p.update(user_id, name, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            Blueprints::Sqlite(s) => s.delete(user_id, name).await,
            Blueprints::Postgres(p) => p.delete(user_id, name).await,
        }
    }

    pub async fn start_run(
        &self,
        user_id: Uuid,
        req: NewBlueprintRun,
    ) -> Result<BlueprintRunRow, Error> {
        match self {
            Blueprints::Sqlite(s) => s.start_run(user_id, req).await,
            Blueprints::Postgres(p) => p.start_run(user_id, req).await,
        }
    }

    pub async fn finish_run(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
    ) -> Result<Option<BlueprintRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.finish_run(user_id, run_id, status, result, error).await,
            Blueprints::Postgres(p) => p.finish_run(user_id, run_id, status, result, error).await,
        }
    }

    pub async fn list_runs(
        &self,
        user_id: Uuid,
        blueprint_id: Uuid,
        limit: i64,
    ) -> Result<Vec<BlueprintRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.list_runs(user_id, blueprint_id, limit).await,
            Blueprints::Postgres(p) => p.list_runs(user_id, blueprint_id, limit).await,
        }
    }

    pub async fn list_recent_runs(
        &self,
        user_id: Uuid,
        limit: i64,
    ) -> Result<Vec<RecentRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.list_recent_runs(user_id, limit).await,
            Blueprints::Postgres(p) => p.list_recent_runs(user_id, limit).await,
        }
    }

    /// [`list_recent_runs`] plus an optional exact `status` filter
    /// (`running` / `ok` / `failed`). Powers the X12 audit center's
    /// runs view, which reuses the tasks-view projection but lets the
    /// operator narrow by outcome.
    pub async fn list_recent_runs_filtered(
        &self,
        user_id: Uuid,
        limit: i64,
        status: Option<&str>,
    ) -> Result<Vec<RecentRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.list_recent_runs_filtered(user_id, limit, status).await,
            Blueprints::Postgres(p) => p.list_recent_runs_filtered(user_id, limit, status).await,
        }
    }

    pub async fn get_run(
        &self,
        user_id: Uuid,
        blueprint_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<BlueprintRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.get_run(user_id, blueprint_id, run_id).await,
            Blueprints::Postgres(p) => p.get_run(user_id, blueprint_id, run_id).await,
        }
    }

    pub async fn delete_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
        match self {
            Blueprints::Sqlite(s) => s.delete_run(user_id, run_id).await,
            Blueprints::Postgres(p) => p.delete_run(user_id, run_id).await,
        }
    }

    pub async fn prune_runs(
        &self,
        user_id: Uuid,
        blueprint_id: Uuid,
        keep: i64,
    ) -> Result<u64, Error> {
        match self {
            Blueprints::Sqlite(s) => s.prune_runs(user_id, blueprint_id, keep).await,
            Blueprints::Postgres(p) => p.prune_runs(user_id, blueprint_id, keep).await,
        }
    }

    pub async fn set_worktree(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        worktree: &str,
    ) -> Result<u64, Error> {
        match self {
            Blueprints::Sqlite(s) => s.set_worktree(user_id, run_id, worktree).await,
            Blueprints::Postgres(p) => p.set_worktree(user_id, run_id, worktree).await,
        }
    }

    pub async fn clear_worktree_if_sandbox(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        sandbox_id: Uuid,
    ) -> Result<u64, Error> {
        match self {
            Blueprints::Sqlite(s) => {
                s.clear_worktree_if_sandbox(user_id, run_id, sandbox_id)
                    .await
            }
            Blueprints::Postgres(p) => {
                p.clear_worktree_if_sandbox(user_id, run_id, sandbox_id)
                    .await
            }
        }
    }

    pub async fn get_run_by_id(
        &self,
        user_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<BlueprintRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.get_run_by_id(user_id, run_id).await,
            Blueprints::Postgres(p) => p.get_run_by_id(user_id, run_id).await,
        }
    }

    pub async fn list_runs_to_prune(
        &self,
        user_id: Uuid,
        blueprint_id: Uuid,
        keep: i64,
    ) -> Result<Vec<BlueprintRunRow>, Error> {
        match self {
            Blueprints::Sqlite(s) => s.list_runs_to_prune(user_id, blueprint_id, keep).await,
            Blueprints::Postgres(p) => p.list_runs_to_prune(user_id, blueprint_id, keep).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedBlueprints {
    inner: Blueprints,
    user_id: Uuid,
}

impl ScopedBlueprints {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<BlueprintRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<BlueprintRow>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<BlueprintRow>, Error> {
        self.inner.get_by_id(self.user_id, id).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewBlueprint) -> Result<BlueprintRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        name: &str,
        req: NewBlueprint,
    ) -> Result<Option<BlueprintRow>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }

    pub async fn start_run(&self, req: NewBlueprintRun) -> Result<BlueprintRunRow, Error> {
        self.inner.start_run(self.user_id, req).await
    }

    pub async fn finish_run(
        &self,
        run_id: Uuid,
        status: &str,
        result: Option<&str>,
        error: Option<&str>,
    ) -> Result<Option<BlueprintRunRow>, Error> {
        self.inner
            .finish_run(self.user_id, run_id, status, result, error)
            .await
    }

    pub async fn list_runs(
        &self,
        blueprint_id: Uuid,
        limit: i64,
    ) -> Result<Vec<BlueprintRunRow>, Error> {
        self.inner
            .list_runs(self.user_id, blueprint_id, limit)
            .await
    }

    pub async fn list_recent_runs(&self, limit: i64) -> Result<Vec<RecentRunRow>, Error> {
        self.inner.list_recent_runs(self.user_id, limit).await
    }

    /// [`ScopedBlueprints::list_recent_runs`] plus an optional exact
    /// `status` filter (X12 audit center runs view).
    pub async fn list_recent_runs_filtered(
        &self,
        limit: i64,
        status: Option<&str>,
    ) -> Result<Vec<RecentRunRow>, Error> {
        self.inner
            .list_recent_runs_filtered(self.user_id, limit, status)
            .await
    }

    pub async fn get_run(
        &self,
        blueprint_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<BlueprintRunRow>, Error> {
        self.inner.get_run(self.user_id, blueprint_id, run_id).await
    }

    pub async fn delete_run(&self, run_id: Uuid) -> Result<u64, Error> {
        self.inner.delete_run(self.user_id, run_id).await
    }

    pub async fn prune_runs(&self, blueprint_id: Uuid, keep: i64) -> Result<u64, Error> {
        self.inner
            .prune_runs(self.user_id, blueprint_id, keep)
            .await
    }

    pub async fn set_worktree(&self, run_id: Uuid, worktree: &str) -> Result<u64, Error> {
        self.inner
            .set_worktree(self.user_id, run_id, worktree)
            .await
    }

    pub async fn clear_worktree_if_sandbox(
        &self,
        run_id: Uuid,
        sandbox_id: Uuid,
    ) -> Result<u64, Error> {
        self.inner
            .clear_worktree_if_sandbox(self.user_id, run_id, sandbox_id)
            .await
    }

    pub async fn get_run_by_id(&self, run_id: Uuid) -> Result<Option<BlueprintRunRow>, Error> {
        self.inner.get_run_by_id(self.user_id, run_id).await
    }

    pub async fn list_runs_to_prune(
        &self,
        blueprint_id: Uuid,
        keep: i64,
    ) -> Result<Vec<BlueprintRunRow>, Error> {
        self.inner
            .list_runs_to_prune(self.user_id, blueprint_id, keep)
            .await
    }
}

fn row_to_blueprint_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<BlueprintRow, Error> {
    use sqlx::Row;
    Ok(BlueprintRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        graph: row.try_get("graph")?,
        skills: row.try_get::<Option<String>, _>("skills")?,
        position: row.try_get::<i64, _>("position")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_blueprint_pg(row: &sqlx::postgres::PgRow) -> Result<BlueprintRow, Error> {
    use sqlx::Row;
    Ok(BlueprintRow {
        id: row.try_get::<Uuid, _>("id")?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        graph: row.try_get("graph")?,
        skills: row.try_get::<Option<String>, _>("skills")?,
        position: row.try_get::<i32, _>("position")? as i64,
        created_at: row.try_get::<chrono::DateTime<chrono::Utc>, _>("created_at")?,
        updated_at: row.try_get::<chrono::DateTime<chrono::Utc>, _>("updated_at")?,
    })
}

fn row_to_run_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<BlueprintRunRow, Error> {
    use sqlx::Row;
    Ok(BlueprintRunRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        blueprint_id: Uuid::parse_str(&row.try_get::<String, _>("blueprint_id")?)?,
        status: row.try_get("status")?,
        inputs: row.try_get("inputs")?,
        result: row.try_get("result")?,
        error: row.try_get("error")?,
        source: row
            .try_get::<Option<String>, _>("source")?
            .unwrap_or_else(|| "manual".into()),
        schedule_id: row
            .try_get::<Option<String>, _>("schedule_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        webhook_event_id: row
            .try_get::<Option<String>, _>("webhook_event_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        sandbox_id: row
            .try_get::<Option<String>, _>("sandbox_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        worktree: row.try_get::<Option<String>, _>("worktree")?,
        started_at: parse_rfc3339(&row.try_get::<String, _>("started_at")?),
        finished_at: row
            .try_get::<Option<String>, _>("finished_at")?
            .map(|s| parse_rfc3339(&s)),
    })
}

fn row_to_run_pg(row: &sqlx::postgres::PgRow) -> Result<BlueprintRunRow, Error> {
    use sqlx::Row;
    Ok(BlueprintRunRow {
        id: row.try_get::<Uuid, _>("id")?,
        blueprint_id: row.try_get::<Uuid, _>("blueprint_id")?,
        status: row.try_get("status")?,
        inputs: row.try_get("inputs")?,
        result: row.try_get("result")?,
        error: row.try_get("error")?,
        source: row
            .try_get::<Option<String>, _>("source")?
            .unwrap_or_else(|| "manual".into()),
        schedule_id: row.try_get::<Option<Uuid>, _>("schedule_id")?,
        webhook_event_id: row.try_get::<Option<Uuid>, _>("webhook_event_id")?,
        sandbox_id: row.try_get::<Option<Uuid>, _>("sandbox_id")?,
        worktree: row.try_get::<Option<String>, _>("worktree")?,
        started_at: row.try_get::<chrono::DateTime<chrono::Utc>, _>("started_at")?,
        finished_at: row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("finished_at")?,
    })
}

fn row_to_recent_run_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<RecentRunRow, Error> {
    use sqlx::Row;
    Ok(RecentRunRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        blueprint_id: Uuid::parse_str(&row.try_get::<String, _>("blueprint_id")?)?,
        blueprint: row.try_get("blueprint_name")?,
        task: row.try_get::<Option<String>, _>("task_name")?,
        source: row
            .try_get::<Option<String>, _>("source")?
            .unwrap_or_else(|| "manual".into()),
        status: row.try_get("status")?,
        error: row.try_get("error")?,
        started_at: parse_rfc3339(&row.try_get::<String, _>("started_at")?),
        finished_at: row
            .try_get::<Option<String>, _>("finished_at")?
            .map(|s| parse_rfc3339(&s)),
    })
}

fn row_to_recent_run_pg(row: &sqlx::postgres::PgRow) -> Result<RecentRunRow, Error> {
    use sqlx::Row;
    Ok(RecentRunRow {
        id: row.try_get::<Uuid, _>("id")?,
        blueprint_id: row.try_get::<Uuid, _>("blueprint_id")?,
        blueprint: row.try_get("blueprint_name")?,
        task: row.try_get::<Option<String>, _>("task_name")?,
        source: row
            .try_get::<Option<String>, _>("source")?
            .unwrap_or_else(|| "manual".into()),
        status: row.try_get("status")?,
        error: row.try_get("error")?,
        started_at: row.try_get::<chrono::DateTime<chrono::Utc>, _>("started_at")?,
        finished_at: row.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("finished_at")?,
    })
}

fn parse_rfc3339(s: &str) -> chrono::DateTime<chrono::Utc> {
    // sqlite's CURRENT_TIMESTAMP is `YYYY-MM-DD HH:MM:SS` (space, no
    // zone); postgres emits RFC 3339. Accept both, UTC.
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| chrono::Utc::now())
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{
        BlueprintRow, BlueprintRunRow, NewBlueprint, NewBlueprintRun, RecentRunRow,
    };

    use super::{
        conflict_if_unique_violation, row_to_blueprint_sqlite, row_to_recent_run_sqlite,
        row_to_run_sqlite,
    };

    #[derive(Clone, Debug)]
    pub struct SqliteBlueprints {
        pub pool: SqlitePool,
    }

    impl SqliteBlueprints {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<BlueprintRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = ? ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_blueprint_sqlite).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<BlueprintRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_blueprint_sqlite).transpose()
        }

        pub async fn get_by_id(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<BlueprintRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_blueprint_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM blueprints WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewBlueprint,
        ) -> Result<BlueprintRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO blueprints (id, user_id, name, description, graph, skills, position) \
                 VALUES (?, ?, ?, ?, ?, ?, COALESCE((SELECT MAX(position) + 1 FROM blueprints WHERE user_id = ?), 0))",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.graph)
            .bind(req.skills.as_deref())
            .bind(user_id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a blueprint named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("blueprints row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewBlueprint,
        ) -> Result<Option<BlueprintRow>, Error> {
            let res = sqlx::query(
                "UPDATE blueprints SET name = ?, description = ?, graph = ?, skills = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.graph)
            .bind(req.skills.as_deref())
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
            let res = sqlx::query("DELETE FROM blueprints WHERE user_id = ? AND name = ?")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn start_run(
            &self,
            user_id: Uuid,
            req: NewBlueprintRun,
        ) -> Result<BlueprintRunRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO blueprint_runs (id, blueprint_id, user_id, status, inputs, source, schedule_id, webhook_event_id, sandbox_id) \
                 VALUES (?, ?, ?, 'running', ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(req.blueprint_id.to_string())
            .bind(user_id.to_string())
            .bind(&req.inputs)
            .bind(&req.source)
            .bind(req.schedule_id.map(|u| u.to_string()))
            .bind(req.webhook_event_id.map(|u| u.to_string()))
            .bind(req.sandbox_id.map(|u| u.to_string()))
            .execute(&self.pool)
            .await?;
            self.get_run(user_id, req.blueprint_id, id)
                .await?
                .ok_or_else(|| Error::Internal("blueprint_runs row missing after insert".into()))
        }

        pub async fn finish_run(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            status: &str,
            result: Option<&str>,
            error: Option<&str>,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let res = sqlx::query(
                "UPDATE blueprint_runs SET status = ?, result = ?, error = ?, finished_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(status)
            .bind(result)
            .bind(error)
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_sqlite).transpose()
        }

        pub async fn list_runs(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            limit: i64,
        ) -> Result<Vec<BlueprintRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? \
                 ORDER BY started_at DESC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_run_sqlite).collect()
        }

        pub async fn list_recent_runs(
            &self,
            user_id: Uuid,
            limit: i64,
        ) -> Result<Vec<RecentRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT r.id, r.blueprint_id, b.name AS blueprint_name, \
                 (SELECT t.name FROM tasks t WHERE t.blueprint_id = r.blueprint_id \
                  AND t.user_id = r.user_id ORDER BY t.position ASC, t.name ASC LIMIT 1) AS task_name, \
                 r.source, r.status, r.error, r.started_at, r.finished_at \
                 FROM blueprint_runs r JOIN blueprints b ON b.id = r.blueprint_id \
                 WHERE r.user_id = ? ORDER BY r.started_at DESC, r.id DESC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_recent_run_sqlite).collect()
        }

        pub async fn list_recent_runs_filtered(
            &self,
            user_id: Uuid,
            limit: i64,
            status: Option<&str>,
        ) -> Result<Vec<RecentRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT r.id, r.blueprint_id, b.name AS blueprint_name, \
                 (SELECT t.name FROM tasks t WHERE t.blueprint_id = r.blueprint_id \
                  AND t.user_id = r.user_id ORDER BY t.position ASC, t.name ASC LIMIT 1) AS task_name, \
                 r.source, r.status, r.error, r.started_at, r.finished_at \
                 FROM blueprint_runs r JOIN blueprints b ON b.id = r.blueprint_id \
                 WHERE r.user_id = ? \
                   AND (? IS NULL OR r.status = ?) \
                 ORDER BY r.started_at DESC, r.id DESC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(status)
            .bind(status)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_recent_run_sqlite).collect()
        }

        pub async fn get_run(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            run_id: Uuid,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(run_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_sqlite).transpose()
        }

        pub async fn delete_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            // events/artifacts share the run's
            // lifecycle — cascade before the row disappears.
            sqlx::query("DELETE FROM run_events WHERE user_id = ? AND run_id = ?")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            sqlx::query("DELETE FROM run_artifacts WHERE user_id = ? AND run_id = ?")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            let res = sqlx::query("DELETE FROM blueprint_runs WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn prune_runs(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            keep: i64,
        ) -> Result<u64, Error> {
            // cascade the pruned runs' events +
            // artifacts with the same predicate, before the rows go.
            sqlx::query(
                "DELETE FROM run_events WHERE user_id = ? AND run_id IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? \
                 ORDER BY started_at DESC LIMIT ?))",
            )
            .bind(user_id.to_string())
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(keep)
            .execute(&self.pool)
            .await?;
            sqlx::query(
                "DELETE FROM run_artifacts WHERE user_id = ? AND run_id IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? \
                 ORDER BY started_at DESC LIMIT ?))",
            )
            .bind(user_id.to_string())
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(keep)
            .execute(&self.pool)
            .await?;
            let res = sqlx::query(
                "DELETE FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? \
                 ORDER BY started_at DESC LIMIT ?)",
            )
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .bind(keep)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn set_worktree(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            worktree: &str,
        ) -> Result<u64, Error> {
            let res =
                sqlx::query("UPDATE blueprint_runs SET worktree = ? WHERE user_id = ? AND id = ?")
                    .bind(worktree)
                    .bind(user_id.to_string())
                    .bind(run_id.to_string())
                    .execute(&self.pool)
                    .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn clear_worktree_if_sandbox(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            sandbox_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE blueprint_runs SET worktree = NULL \
                 WHERE user_id = ? AND id = ? AND sandbox_id = ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(sandbox_id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn get_run_by_id(
            &self,
            user_id: Uuid,
            run_id: Uuid,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_sqlite).transpose()
        }

        /// Rows that `prune_runs` will remove: all the blueprint's
        /// runs, newest first, minus the first `keep`. Plain SELECT +
        /// Rust skip so the removal itself stays in `prune_runs`.
        pub async fn list_runs_to_prune(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            keep: i64,
        ) -> Result<Vec<BlueprintRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = ? AND blueprint_id = ? \
                 ORDER BY started_at DESC, id DESC",
            )
            .bind(user_id.to_string())
            .bind(blueprint_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            Ok(rows
                .iter()
                .map(row_to_run_sqlite)
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .skip(keep.max(0) as usize)
                .collect())
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{
        BlueprintRow, BlueprintRunRow, NewBlueprint, NewBlueprintRun, RecentRunRow,
    };

    use super::{
        conflict_if_unique_violation, row_to_blueprint_pg, row_to_recent_run_pg, row_to_run_pg,
    };

    #[derive(Clone, Debug)]
    pub struct PgBlueprints {
        pub pool: PgPool,
    }

    impl PgBlueprints {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<BlueprintRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = $1 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_blueprint_pg).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<BlueprintRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_blueprint_pg).transpose()
        }

        pub async fn get_by_id(
            &self,
            user_id: Uuid,
            id: Uuid,
        ) -> Result<Option<BlueprintRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, graph, skills, position, created_at, updated_at FROM blueprints \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_blueprint_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM blueprints WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewBlueprint,
        ) -> Result<BlueprintRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO blueprints (id, user_id, name, description, graph, skills, position) \
                 VALUES ($1, $2, $3, $4, $5, $6, COALESCE((SELECT MAX(position) + 1 FROM blueprints WHERE user_id = $7), 0))",
            )
            .bind(id)
            .bind(user_id)
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.graph)
            .bind(req.skills.as_deref())
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a blueprint named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("blueprints row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewBlueprint,
        ) -> Result<Option<BlueprintRow>, Error> {
            let res = sqlx::query(
                "UPDATE blueprints SET name = $1, description = $2, graph = $3, skills = $4, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $5 AND name = $6",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.graph)
            .bind(req.skills.as_deref())
            .bind(user_id)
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
            let res = sqlx::query("DELETE FROM blueprints WHERE user_id = $1 AND name = $2")
                .bind(user_id)
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn start_run(
            &self,
            user_id: Uuid,
            req: NewBlueprintRun,
        ) -> Result<BlueprintRunRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO blueprint_runs (id, blueprint_id, user_id, status, inputs, source, schedule_id, webhook_event_id, sandbox_id) \
                 VALUES ($1, $2, $3, 'running', $4, $5, $6, $7, $8)",
            )
            .bind(id)
            .bind(req.blueprint_id)
            .bind(user_id)
            .bind(&req.inputs)
            .bind(&req.source)
            .bind(req.schedule_id)
            .bind(req.webhook_event_id)
            .bind(req.sandbox_id)
            .execute(&self.pool)
            .await?;
            self.get_run(user_id, req.blueprint_id, id)
                .await?
                .ok_or_else(|| Error::Internal("blueprint_runs row missing after insert".into()))
        }

        pub async fn finish_run(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            status: &str,
            result: Option<&str>,
            error: Option<&str>,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let res = sqlx::query(
                "UPDATE blueprint_runs SET status = $1, result = $2, error = $3, finished_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $4 AND id = $5",
            )
            .bind(status)
            .bind(result)
            .bind(error)
            .bind(user_id)
            .bind(run_id)
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id)
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_pg).transpose()
        }

        pub async fn list_runs(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            limit: i64,
        ) -> Result<Vec<BlueprintRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = $1 AND blueprint_id = $2 \
                 ORDER BY started_at DESC LIMIT $3",
            )
            .bind(user_id)
            .bind(blueprint_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_run_pg).collect()
        }

        pub async fn list_recent_runs(
            &self,
            user_id: Uuid,
            limit: i64,
        ) -> Result<Vec<RecentRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT r.id, r.blueprint_id, b.name AS blueprint_name, \
                 (SELECT t.name FROM tasks t WHERE t.blueprint_id = r.blueprint_id \
                  AND t.user_id = r.user_id ORDER BY t.position ASC, t.name ASC LIMIT 1) AS task_name, \
                 r.source, r.status, r.error, r.started_at, r.finished_at \
                 FROM blueprint_runs r JOIN blueprints b ON b.id = r.blueprint_id \
                 WHERE r.user_id = $1 ORDER BY r.started_at DESC, r.id DESC LIMIT $2",
            )
            .bind(user_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_recent_run_pg).collect()
        }

        pub async fn list_recent_runs_filtered(
            &self,
            user_id: Uuid,
            limit: i64,
            status: Option<&str>,
        ) -> Result<Vec<RecentRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT r.id, r.blueprint_id, b.name AS blueprint_name, \
                 (SELECT t.name FROM tasks t WHERE t.blueprint_id = r.blueprint_id \
                  AND t.user_id = r.user_id ORDER BY t.position ASC, t.name ASC LIMIT 1) AS task_name, \
                 r.source, r.status, r.error, r.started_at, r.finished_at \
                 FROM blueprint_runs r JOIN blueprints b ON b.id = r.blueprint_id \
                 WHERE r.user_id = $1 \
                   AND ($2::text IS NULL OR r.status = $2) \
                 ORDER BY r.started_at DESC, r.id DESC LIMIT $3",
            )
            .bind(user_id)
            .bind(status)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_recent_run_pg).collect()
        }

        pub async fn get_run(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            run_id: Uuid,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = $1 AND blueprint_id = $2 AND id = $3",
            )
            .bind(user_id)
            .bind(blueprint_id)
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_pg).transpose()
        }

        pub async fn delete_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            // events/artifacts share the run's
            // lifecycle — cascade before the row disappears.
            sqlx::query("DELETE FROM run_events WHERE user_id = $1 AND run_id = $2")
                .bind(user_id)
                .bind(run_id)
                .execute(&self.pool)
                .await?;
            sqlx::query("DELETE FROM run_artifacts WHERE user_id = $1 AND run_id = $2")
                .bind(user_id)
                .bind(run_id)
                .execute(&self.pool)
                .await?;
            let res = sqlx::query("DELETE FROM blueprint_runs WHERE user_id = $1 AND id = $2")
                .bind(user_id)
                .bind(run_id)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn prune_runs(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            keep: i64,
        ) -> Result<u64, Error> {
            // cascade the pruned runs' events +
            // artifacts with the same predicate, before the rows go.
            sqlx::query(
                "DELETE FROM run_events WHERE user_id = $1 AND run_id IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = $2 AND blueprint_id = $3 AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = $4 AND blueprint_id = $5 \
                 ORDER BY started_at DESC LIMIT $6))",
            )
            .bind(user_id)
            .bind(user_id)
            .bind(blueprint_id)
            .bind(user_id)
            .bind(blueprint_id)
            .bind(keep)
            .execute(&self.pool)
            .await?;
            sqlx::query(
                "DELETE FROM run_artifacts WHERE user_id = $1 AND run_id IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = $2 AND blueprint_id = $3 AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = $4 AND blueprint_id = $5 \
                 ORDER BY started_at DESC LIMIT $6))",
            )
            .bind(user_id)
            .bind(user_id)
            .bind(blueprint_id)
            .bind(user_id)
            .bind(blueprint_id)
            .bind(keep)
            .execute(&self.pool)
            .await?;
            let res = sqlx::query(
                "DELETE FROM blueprint_runs WHERE user_id = $1 AND blueprint_id = $2 AND id NOT IN (\
                 SELECT id FROM blueprint_runs WHERE user_id = $3 AND blueprint_id = $4 \
                 ORDER BY started_at DESC LIMIT $5)",
            )
            .bind(user_id)
            .bind(blueprint_id)
            .bind(user_id)
            .bind(blueprint_id)
            .bind(keep)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn set_worktree(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            worktree: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE blueprint_runs SET worktree = $1 WHERE user_id = $2 AND id = $3",
            )
            .bind(worktree)
            .bind(user_id)
            .bind(run_id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn clear_worktree_if_sandbox(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            sandbox_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE blueprint_runs SET worktree = NULL \
                 WHERE user_id = $1 AND id = $2 AND sandbox_id = $3",
            )
            .bind(user_id)
            .bind(run_id)
            .bind(sandbox_id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn get_run_by_id(
            &self,
            user_id: Uuid,
            run_id: Uuid,
        ) -> Result<Option<BlueprintRunRow>, Error> {
            let row = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id)
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_run_pg).transpose()
        }

        /// Rows that `prune_runs` will remove: all the blueprint's
        /// runs, newest first, minus the first `keep`. Plain SELECT +
        /// Rust skip so the removal itself stays in `prune_runs`.
        pub async fn list_runs_to_prune(
            &self,
            user_id: Uuid,
            blueprint_id: Uuid,
            keep: i64,
        ) -> Result<Vec<BlueprintRunRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, blueprint_id, status, inputs, result, error, source, schedule_id, webhook_event_id, sandbox_id, worktree, started_at, finished_at \
                 FROM blueprint_runs WHERE user_id = $1 AND blueprint_id = $2 \
                 ORDER BY started_at DESC, id DESC",
            )
            .bind(user_id)
            .bind(blueprint_id)
            .fetch_all(&self.pool)
            .await?;
            Ok(rows
                .iter()
                .map(row_to_run_pg)
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .skip(keep.max(0) as usize)
                .collect())
        }
    }
}
