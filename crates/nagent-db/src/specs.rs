//! Per-user specs repository (plan 1797495944528, HL6 / P1-6,
//! migration 0048).
//!
//! One row per spec-first-loop document. The row carries the lifecycle
//! ONLY — the `## Spec` / `## Plan` / `## Tasks` content lives in the
//! session worktree (`.nagent/specs/<id>.md`), versioned with the repo.
//!
//! The stage machine is enforced with compare-and-set updates
//! ([`Specs::transition`]): a gate decision or a review request applies
//! only when the row is in one of the expected `from` stages, so two
//! concurrent writers can never double-advance a spec. The stages
//! themselves are server constants (`nagent-server/src/specs/`); this
//! crate stores the free TEXT (same posture as `blueprint_runs.source`).
//!
//! Same shape as [`crate::monitors`]: engine-agnostic enum + scoped
//! view.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewSpec, SpecRow};

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| Utc::now())
}

fn row_to_spec_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<SpecRow, Error> {
    use sqlx::Row;
    Ok(SpecRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        session_id: row
            .try_get::<Option<String>, _>("session_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        sandbox_id: row
            .try_get::<Option<String>, _>("sandbox_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        title: row.try_get("title")?,
        intake: row.try_get("intake")?,
        stage: row.try_get("stage")?,
        spec_path: row.try_get("spec_path")?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_spec_pg(row: &sqlx::postgres::PgRow) -> Result<SpecRow, Error> {
    use sqlx::Row;
    Ok(SpecRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        session_id: row
            .try_get::<Option<String>, _>("session_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        sandbox_id: row
            .try_get::<Option<String>, _>("sandbox_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        title: row.try_get("title")?,
        intake: row.try_get("intake")?,
        stage: row.try_get("stage")?,
        spec_path: row.try_get("spec_path")?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

#[derive(Debug, Clone)]
pub enum Specs {
    Sqlite(sqlite::SqliteSpecs),
    Postgres(postgres::PgSpecs),
}

impl Specs {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteSpecs::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgSpecs::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedSpecs {
        ScopedSpecs {
            inner: self.clone(),
            user_id,
        }
    }

    /// Every spec of the user, newest activity first (the drawer and
    /// the `GET /api/specs` list).
    pub async fn list(&self, user_id: Uuid) -> Result<Vec<SpecRow>, Error> {
        match self {
            Specs::Sqlite(s) => s.list(user_id).await,
            Specs::Postgres(p) => p.list(user_id).await,
        }
    }

    /// The specs of one chat session (newest activity first).
    pub async fn list_for_session(
        &self,
        user_id: Uuid,
        session_id: Uuid,
    ) -> Result<Vec<SpecRow>, Error> {
        match self {
            Specs::Sqlite(s) => s.list_for_session(user_id, session_id).await,
            Specs::Postgres(p) => p.list_for_session(user_id, session_id).await,
        }
    }

    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<SpecRow>, Error> {
        match self {
            Specs::Sqlite(s) => s.get_by_id(id).await,
            Specs::Postgres(p) => p.get_by_id(id).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            Specs::Sqlite(s) => s.count(user_id).await,
            Specs::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewSpec) -> Result<SpecRow, Error> {
        match self {
            Specs::Sqlite(s) => s.create(user_id, req).await,
            Specs::Postgres(p) => p.create(user_id, req).await,
        }
    }

    /// Compare-and-set stage transition: applies only when the row is
    /// currently in one of `from`. Returns `Ok(true)` when the row
    /// transitioned. Every stage move in the loop (gate decisions,
    /// review requests) goes through this — two concurrent writers can
    /// never double-advance a spec.
    pub async fn transition(
        &self,
        user_id: Uuid,
        id: Uuid,
        from: &[&str],
        to: &str,
    ) -> Result<bool, Error> {
        match self {
            Specs::Sqlite(s) => s.transition(user_id, id, from, to).await,
            Specs::Postgres(p) => p.transition(user_id, id, from, to).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            Specs::Sqlite(s) => s.delete(user_id, id).await,
            Specs::Postgres(p) => p.delete(user_id, id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedSpecs {
    inner: Specs,
    user_id: Uuid,
}

impl ScopedSpecs {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<SpecRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn list_for_session(&self, session_id: Uuid) -> Result<Vec<SpecRow>, Error> {
        self.inner.list_for_session(self.user_id, session_id).await
    }

    /// Fetch one spec by id, scoped to this user (`None` for a foreign
    /// or missing id — an indistinguishable 404 at the route).
    pub async fn get_by_id(&self, id: Uuid) -> Result<Option<SpecRow>, Error> {
        Ok(self
            .inner
            .get_by_id(id)
            .await?
            .filter(|r| r.user_id == self.user_id))
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewSpec) -> Result<SpecRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn transition(&self, id: Uuid, from: &[&str], to: &str) -> Result<bool, Error> {
        self.inner.transition(self.user_id, id, from, to).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, id).await
    }
}

/// Build the `stage IN (…)` fragment for the CAS transition. The
/// placeholder count is the only dynamic part — every stage value is a
/// bind parameter, and the callers pass server-side constants.
fn in_placeholders(n: usize, pg: bool) -> String {
    if n == 0 {
        // Fail closed: an empty `from` list matches nothing.
        return if pg {
            "$0".to_string()
        } else {
            "?".to_string()
        };
    }
    (1..=n)
        .map(|i| if pg { format!("${i}") } else { "?".to_string() })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewSpec, SpecRow};

    use super::{in_placeholders, row_to_spec_sqlite};

    const COLS: &str = "id, user_id, session_id, sandbox_id, title, intake, stage, spec_path, \
                        created_at, updated_at";

    #[derive(Clone, Debug)]
    pub struct SqliteSpecs {
        pub pool: SqlitePool,
    }

    impl SqliteSpecs {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SpecRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM specs WHERE user_id = ? ORDER BY updated_at DESC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_spec_sqlite).collect()
        }

        pub async fn list_for_session(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<SpecRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM specs WHERE user_id = ? AND session_id = ? \
                 ORDER BY updated_at DESC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(session_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_spec_sqlite).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<SpecRow>, Error> {
            let sql = format!("SELECT {COLS} FROM specs WHERE id = ?");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_spec_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM specs WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSpec) -> Result<SpecRow, Error> {
            let id = req.id;
            sqlx::query(
                "INSERT INTO specs (id, user_id, session_id, sandbox_id, title, intake, stage, spec_path) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.session_id.map(|u| u.to_string()))
            .bind(req.sandbox_id.map(|u| u.to_string()))
            .bind(&req.title)
            .bind(&req.intake)
            .bind(&req.stage)
            .bind(&req.spec_path)
            .execute(&self.pool)
            .await?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("specs row missing after insert".into()))
        }

        pub async fn transition(
            &self,
            user_id: Uuid,
            id: Uuid,
            from: &[&str],
            to: &str,
        ) -> Result<bool, Error> {
            if from.is_empty() {
                return Ok(false);
            }
            // Placeholder order in the SQL text: `to` (SET clause)
            // first, then user_id, id, then the IN-list.
            let sql = format!(
                "UPDATE specs SET stage = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ? AND stage IN ({})",
                in_placeholders(from.len(), false)
            );
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(to);
            q = q.bind(user_id.to_string()).bind(id.to_string());
            for stage in from {
                q = q.bind(*stage);
            }
            let res = q.execute(&self.pool).await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM specs WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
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
    use crate::types::{NewSpec, SpecRow};

    use super::{in_placeholders, row_to_spec_pg};

    const COLS: &str = "id, user_id, session_id, sandbox_id, title, intake, stage, spec_path, \
                        created_at, updated_at";

    #[derive(Clone, Debug)]
    pub struct PgSpecs {
        pub pool: PgPool,
    }

    impl PgSpecs {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SpecRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM specs WHERE user_id = $1 ORDER BY updated_at DESC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_spec_pg).collect()
        }

        pub async fn list_for_session(
            &self,
            user_id: Uuid,
            session_id: Uuid,
        ) -> Result<Vec<SpecRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM specs WHERE user_id = $1 AND session_id = $2 \
                 ORDER BY updated_at DESC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(session_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_spec_pg).collect()
        }

        pub async fn get_by_id(&self, id: Uuid) -> Result<Option<SpecRow>, Error> {
            let sql = format!("SELECT {COLS} FROM specs WHERE id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_spec_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM specs WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSpec) -> Result<SpecRow, Error> {
            let id = req.id;
            sqlx::query(
                "INSERT INTO specs (id, user_id, session_id, sandbox_id, title, intake, stage, spec_path) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.session_id.map(|u| u.to_string()))
            .bind(req.sandbox_id.map(|u| u.to_string()))
            .bind(&req.title)
            .bind(&req.intake)
            .bind(&req.stage)
            .bind(&req.spec_path)
            .execute(&self.pool)
            .await?;
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("specs row missing after insert".into()))
        }

        pub async fn transition(
            &self,
            user_id: Uuid,
            id: Uuid,
            from: &[&str],
            to: &str,
        ) -> Result<bool, Error> {
            if from.is_empty() {
                return Ok(false);
            }
            // Placeholder map: $1 user_id, $2 id, $3..$(2+n) the
            // `from` stages, $(n+3) the `to` stage. sqlx binds
            // positionally in call order.
            let in_sql = in_placeholders(from.len(), true);
            let to_idx = from.len() + 3;
            let sql = format!(
                "UPDATE specs SET stage = ${to_idx}, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $1 AND id = $2 AND stage IN ({in_sql})"
            );
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .bind(id.to_string());
            for stage in from {
                q = q.bind(*stage);
            }
            let res = q.bind(to).execute(&self.pool).await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM specs WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
