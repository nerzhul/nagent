//! Per-user persisted run event log + artifacts (plan 1797854400000,
//! H6 async headless run API, migration 0031).
//!
//! Runs used to be SSE-only; headless callers now poll
//! `GET /api/runs/:id/events?after=<seq>`. `run_events` keeps every
//! `RunEvent` as JSON with a per-run monotonic `seq`; `run_artifacts`
//! keeps named run outputs. Both tables carry `user_id` so every read
//! is `for_user`-scoped. Event/artifact bodies inherit the existing
//! output caps + redaction and never contain a credential (AGENTS.md
//! §6). Rows share the run row's lifecycle (deleted with the run, on
//! run deletion and on pruning).

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::schedules::parse_ts;
use crate::types::{NewRunArtifact, NewRunEvent, RunArtifactRow, RunEventRow};

#[derive(Debug, Clone)]
pub enum RunEvents {
    Sqlite(sqlite::SqliteRunEvents),
    Postgres(postgres::PgRunEvents),
}

impl RunEvents {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteRunEvents::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgRunEvents::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedRunEvents {
        ScopedRunEvents {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn append(&self, user_id: Uuid, req: NewRunEvent) -> Result<RunEventRow, Error> {
        match self {
            RunEvents::Sqlite(s) => s.append(user_id, req).await,
            RunEvents::Postgres(p) => p.append(user_id, req).await,
        }
    }

    /// Events of one run with `seq > after`, ascending, capped at
    /// `limit` — the poll contract of `GET /api/runs/:id/events`.
    pub async fn list_after(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        after: i64,
        limit: i64,
    ) -> Result<Vec<RunEventRow>, Error> {
        match self {
            RunEvents::Sqlite(s) => s.list_after(user_id, run_id, after, limit).await,
            RunEvents::Postgres(p) => p.list_after(user_id, run_id, after, limit).await,
        }
    }

    pub async fn count(&self, user_id: Uuid, run_id: Uuid) -> Result<i64, Error> {
        match self {
            RunEvents::Sqlite(s) => s.count(user_id, run_id).await,
            RunEvents::Postgres(p) => p.count(user_id, run_id).await,
        }
    }

    pub async fn put_artifact(
        &self,
        user_id: Uuid,
        req: NewRunArtifact,
    ) -> Result<RunArtifactRow, Error> {
        match self {
            RunEvents::Sqlite(s) => s.put_artifact(user_id, req).await,
            RunEvents::Postgres(p) => p.put_artifact(user_id, req).await,
        }
    }

    /// Artifact metadata of one run (no `body` — the list endpoint
    /// must stay cheap; `get_artifact` fetches the body).
    pub async fn list_artifacts(
        &self,
        user_id: Uuid,
        run_id: Uuid,
    ) -> Result<Vec<RunArtifactRow>, Error> {
        match self {
            RunEvents::Sqlite(s) => s.list_artifacts(user_id, run_id).await,
            RunEvents::Postgres(p) => p.list_artifacts(user_id, run_id).await,
        }
    }

    pub async fn get_artifact(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        name: &str,
    ) -> Result<Option<RunArtifactRow>, Error> {
        match self {
            RunEvents::Sqlite(s) => s.get_artifact(user_id, run_id, name).await,
            RunEvents::Postgres(p) => p.get_artifact(user_id, run_id, name).await,
        }
    }

    /// Cascade: drop a run's events + artifacts (run deletion /
    /// pruning). Returns the number of deleted event rows.
    pub async fn delete_for_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
        match self {
            RunEvents::Sqlite(s) => s.delete_for_run(user_id, run_id).await,
            RunEvents::Postgres(p) => p.delete_for_run(user_id, run_id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedRunEvents {
    inner: RunEvents,
    user_id: Uuid,
}

impl ScopedRunEvents {
    pub async fn append(&self, req: NewRunEvent) -> Result<RunEventRow, Error> {
        self.inner.append(self.user_id, req).await
    }

    pub async fn list_after(
        &self,
        run_id: Uuid,
        after: i64,
        limit: i64,
    ) -> Result<Vec<RunEventRow>, Error> {
        self.inner
            .list_after(self.user_id, run_id, after, limit)
            .await
    }

    pub async fn count(&self, run_id: Uuid) -> Result<i64, Error> {
        self.inner.count(self.user_id, run_id).await
    }

    pub async fn put_artifact(&self, req: NewRunArtifact) -> Result<RunArtifactRow, Error> {
        self.inner.put_artifact(self.user_id, req).await
    }

    pub async fn list_artifacts(&self, run_id: Uuid) -> Result<Vec<RunArtifactRow>, Error> {
        self.inner.list_artifacts(self.user_id, run_id).await
    }

    pub async fn get_artifact(
        &self,
        run_id: Uuid,
        name: &str,
    ) -> Result<Option<RunArtifactRow>, Error> {
        self.inner.get_artifact(self.user_id, run_id, name).await
    }

    pub async fn delete_for_run(&self, run_id: Uuid) -> Result<u64, Error> {
        self.inner.delete_for_run(self.user_id, run_id).await
    }
}

fn event_row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<RunEventRow, Error> {
    use sqlx::Row;
    Ok(RunEventRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        seq: row.try_get("seq")?,
        ts: parse_ts(&row.try_get::<String, _>("ts")?),
        event: row.try_get("event")?,
    })
}

fn event_row_to_pg(row: &sqlx::postgres::PgRow) -> Result<RunEventRow, Error> {
    use sqlx::Row;
    Ok(RunEventRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        seq: row.try_get("seq")?,
        ts: parse_ts(&row.try_get::<String, _>("ts")?),
        event: row.try_get("event")?,
    })
}

fn artifact_row_to_sqlite(
    row: &sqlx::sqlite::SqliteRow,
    with_body: bool,
) -> Result<RunArtifactRow, Error> {
    use sqlx::Row;
    Ok(RunArtifactRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        content_type: row.try_get("content_type")?,
        size: row.try_get("size")?,
        body: if with_body {
            row.try_get("body")?
        } else {
            String::new()
        },
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
    })
}

fn artifact_row_to_pg(
    row: &sqlx::postgres::PgRow,
    with_body: bool,
) -> Result<RunArtifactRow, Error> {
    use sqlx::Row;
    Ok(RunArtifactRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        content_type: row.try_get("content_type")?,
        size: row.try_get("size")?,
        body: if with_body {
            row.try_get("body")?
        } else {
            String::new()
        },
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
    })
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewRunArtifact, NewRunEvent, RunArtifactRow, RunEventRow};

    use super::{artifact_row_to_sqlite, event_row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteRunEvents {
        pub pool: SqlitePool,
    }

    impl SqliteRunEvents {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn append(&self, user_id: Uuid, req: NewRunEvent) -> Result<RunEventRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO run_events (id, run_id, user_id, seq, event) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(req.run_id.to_string())
            .bind(user_id.to_string())
            .bind(req.seq)
            .bind(&req.event)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, run_id, user_id, seq, ts, event FROM run_events WHERE id = ?",
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(event_row_to_sqlite)
                .transpose()
                .map(|o| o.expect("run_events row missing after insert"))
        }

        pub async fn list_after(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            after: i64,
            limit: i64,
        ) -> Result<Vec<RunEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, run_id, user_id, seq, ts, event FROM run_events \
                 WHERE user_id = ? AND run_id = ? AND seq > ? \
                 ORDER BY seq ASC LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(after)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(event_row_to_sqlite).collect()
        }

        pub async fn count(&self, user_id: Uuid, run_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM run_events WHERE user_id = ? AND run_id = ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.try_get("n")?)
        }

        pub async fn put_artifact(
            &self,
            user_id: Uuid,
            req: NewRunArtifact,
        ) -> Result<RunArtifactRow, Error> {
            let id = Uuid::new_v4();
            let size = req.body.len() as i64;
            sqlx::query(
                "INSERT INTO run_artifacts (id, run_id, user_id, name, kind, content_type, size, body) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(req.run_id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.content_type)
            .bind(size)
            .bind(&req.body)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, body, created_at FROM run_artifacts WHERE id = ?",
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(|r| artifact_row_to_sqlite(r, true))
                .transpose()
                .map(|o| o.expect("run_artifacts row missing after insert"))
        }

        pub async fn list_artifacts(
            &self,
            user_id: Uuid,
            run_id: Uuid,
        ) -> Result<Vec<RunArtifactRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, created_at FROM run_artifacts \
                 WHERE user_id = ? AND run_id = ? ORDER BY created_at ASC, id ASC",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter()
                .map(|r| artifact_row_to_sqlite(r, false))
                .collect()
        }

        pub async fn get_artifact(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            name: &str,
        ) -> Result<Option<RunArtifactRow>, Error> {
            let row = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, body, created_at FROM run_artifacts \
                 WHERE user_id = ? AND run_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(|r| artifact_row_to_sqlite(r, true))
                .transpose()
        }

        pub async fn delete_for_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM run_events WHERE user_id = ? AND run_id = ?")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            sqlx::query("DELETE FROM run_artifacts WHERE user_id = ? AND run_id = ?")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewRunArtifact, NewRunEvent, RunArtifactRow, RunEventRow};

    use super::{artifact_row_to_pg, event_row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgRunEvents {
        pub pool: PgPool,
    }

    impl PgRunEvents {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn append(&self, user_id: Uuid, req: NewRunEvent) -> Result<RunEventRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO run_events (id, run_id, user_id, seq, event) VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id.to_string())
            .bind(req.run_id.to_string())
            .bind(user_id.to_string())
            .bind(req.seq)
            .bind(&req.event)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, run_id, user_id, seq, ts, event FROM run_events WHERE id = $1",
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(event_row_to_pg)
                .transpose()
                .map(|o| o.expect("run_events row missing after insert"))
        }

        pub async fn list_after(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            after: i64,
            limit: i64,
        ) -> Result<Vec<RunEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, run_id, user_id, seq, ts, event FROM run_events \
                 WHERE user_id = $1 AND run_id = $2 AND seq > $3 \
                 ORDER BY seq ASC LIMIT $4",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(after)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(event_row_to_pg).collect()
        }

        pub async fn count(&self, user_id: Uuid, run_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM run_events WHERE user_id = $1 AND run_id = $2",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_one(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.try_get("n")?)
        }

        pub async fn put_artifact(
            &self,
            user_id: Uuid,
            req: NewRunArtifact,
        ) -> Result<RunArtifactRow, Error> {
            let id = Uuid::new_v4();
            let size = req.body.len() as i64;
            sqlx::query(
                "INSERT INTO run_artifacts (id, run_id, user_id, name, kind, content_type, size, body) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id.to_string())
            .bind(req.run_id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.content_type)
            .bind(size)
            .bind(&req.body)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, body, created_at FROM run_artifacts WHERE id = $1",
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(|r| artifact_row_to_pg(r, true))
                .transpose()
                .map(|o| o.expect("run_artifacts row missing after insert"))
        }

        pub async fn list_artifacts(
            &self,
            user_id: Uuid,
            run_id: Uuid,
        ) -> Result<Vec<RunArtifactRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, created_at FROM run_artifacts \
                 WHERE user_id = $1 AND run_id = $2 ORDER BY created_at ASC, id ASC",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(|r| artifact_row_to_pg(r, false)).collect()
        }

        pub async fn get_artifact(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            name: &str,
        ) -> Result<Option<RunArtifactRow>, Error> {
            let row = sqlx::query(
                "SELECT id, run_id, user_id, name, kind, content_type, size, body, created_at FROM run_artifacts \
                 WHERE user_id = $1 AND run_id = $2 AND name = $3",
            )
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(|r| artifact_row_to_pg(r, true))
                .transpose()
        }

        pub async fn delete_for_run(&self, user_id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM run_events WHERE user_id = $1 AND run_id = $2")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            sqlx::query("DELETE FROM run_artifacts WHERE user_id = $1 AND run_id = $2")
                .bind(user_id.to_string())
                .bind(run_id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}
