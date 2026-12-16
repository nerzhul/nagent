//! Per-user pending headless approvals repository (plan 1796658886857
//! §3.3, migration 0023).
//!
//! A row parks one tool call made by a headless (scheduled / webhook)
//! run that needs human consent before it can proceed. `args_summary`
//! is capped and redacted by the CALLER before insert — it must never
//! contain a credential (AGENTS.md §6); only the tool name and a
//! short argument summary are stored. Same enum + scoped-view shape as
//! [`crate::tasks`].

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::schedules::parse_ts;
use crate::types::{NewPendingApproval, PendingApprovalRow};

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_APPROVED: &str = "approved";
pub const STATUS_DENIED: &str = "denied";

#[derive(Debug, Clone)]
pub enum PendingApprovals {
    Sqlite(sqlite::SqlitePendingApprovals),
    Postgres(postgres::PgPendingApprovals),
}

impl PendingApprovals {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqlitePendingApprovals::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgPendingApprovals::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedPendingApprovals {
        ScopedPendingApprovals {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn create(
        &self,
        user_id: Uuid,
        req: NewPendingApproval,
    ) -> Result<PendingApprovalRow, Error> {
        match self {
            PendingApprovals::Sqlite(s) => s.create(user_id, req).await,
            PendingApprovals::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn list(
        &self,
        user_id: Uuid,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<PendingApprovalRow>, Error> {
        match self {
            PendingApprovals::Sqlite(s) => s.list(user_id, status, limit).await,
            PendingApprovals::Postgres(p) => p.list(user_id, status, limit).await,
        }
    }

    /// Decide one pending approval. Only `pending` rows are
    /// transitionable; returns `None` otherwise so a double-approve
    /// cannot silently flip a denial.
    pub async fn decide(
        &self,
        user_id: Uuid,
        id: Uuid,
        status: &str,
    ) -> Result<Option<PendingApprovalRow>, Error> {
        match self {
            PendingApprovals::Sqlite(s) => s.decide(user_id, id, status).await,
            PendingApprovals::Postgres(p) => p.decide(user_id, id, status).await,
        }
    }

    /// Record an autonomous approval (P0-1 / HL2, migration `0046`):
    /// the runtime skipped the park on the task's scoped grant, and
    /// the run's approval surface must show that the call went through
    /// without a human. The row is born `approved` with
    /// `decided_by = scoped_grant` — `decide` never touches it (it
    /// only transitions `pending` rows). `args_summary` is capped by
    /// the CALLER like every other row (AGENTS.md §6).
    pub async fn record_auto(
        &self,
        user_id: Uuid,
        run_id: Uuid,
        tool_name: &str,
        args_summary: &str,
    ) -> Result<PendingApprovalRow, Error> {
        match self {
            PendingApprovals::Sqlite(s) => {
                s.record_auto(user_id, run_id, tool_name, args_summary)
                    .await
            }
            PendingApprovals::Postgres(p) => {
                p.record_auto(user_id, run_id, tool_name, args_summary)
                    .await
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedPendingApprovals {
    inner: PendingApprovals,
    user_id: Uuid,
}

impl ScopedPendingApprovals {
    pub async fn create(&self, req: NewPendingApproval) -> Result<PendingApprovalRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn list(
        &self,
        status: Option<&str>,
        limit: i64,
    ) -> Result<Vec<PendingApprovalRow>, Error> {
        self.inner.list(self.user_id, status, limit).await
    }

    pub async fn decide(
        &self,
        id: Uuid,
        status: &str,
    ) -> Result<Option<PendingApprovalRow>, Error> {
        self.inner.decide(self.user_id, id, status).await
    }

    pub async fn record_auto(
        &self,
        run_id: Uuid,
        tool_name: &str,
        args_summary: &str,
    ) -> Result<PendingApprovalRow, Error> {
        self.inner
            .record_auto(self.user_id, run_id, tool_name, args_summary)
            .await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<PendingApprovalRow, Error> {
    use sqlx::Row;
    Ok(PendingApprovalRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        tool_name: row.try_get("tool_name")?,
        args_summary: row.try_get("args_summary")?,
        status: row.try_get("status")?,
        decided_at: row
            .try_get::<Option<String>, _>("decided_at")?
            .map(|s| parse_ts(&s)),
        decided_by: row.try_get::<Option<String>, _>("decided_by")?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<PendingApprovalRow, Error> {
    use sqlx::Row;
    Ok(PendingApprovalRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        run_id: Uuid::parse_str(&row.try_get::<String, _>("run_id")?)?,
        tool_name: row.try_get("tool_name")?,
        args_summary: row.try_get("args_summary")?,
        status: row.try_get("status")?,
        decided_at: row
            .try_get::<Option<String>, _>("decided_at")?
            .map(|s| parse_ts(&s)),
        decided_by: row.try_get::<Option<String>, _>("decided_by")?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
    })
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewPendingApproval, PendingApprovalRow};

    use super::row_to_sqlite;

    #[derive(Clone, Debug)]
    pub struct SqlitePendingApprovals {
        pub pool: SqlitePool,
    }

    impl SqlitePendingApprovals {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewPendingApproval,
        ) -> Result<PendingApprovalRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO pending_approvals (id, user_id, run_id, tool_name, args_summary) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.run_id.to_string())
            .bind(&req.tool_name)
            .bind(&req.args_summary)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE id = ?"
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(row_to_sqlite)
                .transpose()
                .map(|o| o.expect("pending_approvals row missing after insert"))
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            status: Option<&str>,
            limit: i64,
        ) -> Result<Vec<PendingApprovalRow>, Error> {
            let rows = match status {
                Some(st) => sqlx::query(
                    "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals \
                     WHERE user_id = ? AND status = ? ORDER BY created_at DESC, id DESC LIMIT ?"
                )
                .bind(user_id.to_string())
                .bind(st)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
                None => sqlx::query(
                    "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals \
                     WHERE user_id = ? ORDER BY created_at DESC, id DESC LIMIT ?"
                )
                .bind(user_id.to_string())
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
            };
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn decide(
            &self,
            user_id: Uuid,
            id: Uuid,
            status: &str,
        ) -> Result<Option<PendingApprovalRow>, Error> {
            let res = sqlx::query(
                "UPDATE pending_approvals SET status = ?, decided_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ? AND status = 'pending'",
            )
            .bind(status)
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE user_id = ? AND id = ?"
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn record_auto(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            tool_name: &str,
            args_summary: &str,
        ) -> Result<PendingApprovalRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO pending_approvals \
                     (id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by) \
                 VALUES (?, ?, ?, ?, ?, 'approved', CURRENT_TIMESTAMP, 'scoped_grant')",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(tool_name)
            .bind(args_summary)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE id = ?"
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(row_to_sqlite)
                .transpose()
                .map(|o| o.expect("pending_approvals row missing after insert"))
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewPendingApproval, PendingApprovalRow};

    use super::row_to_pg;

    #[derive(Clone, Debug)]
    pub struct PgPendingApprovals {
        pub pool: PgPool,
    }

    impl PgPendingApprovals {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewPendingApproval,
        ) -> Result<PendingApprovalRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO pending_approvals (id, user_id, run_id, tool_name, args_summary) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(req.run_id.to_string())
            .bind(&req.tool_name)
            .bind(&req.args_summary)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE id = $1"
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(row_to_pg)
                .transpose()
                .map(|o| o.expect("pending_approvals row missing after insert"))
        }

        pub async fn list(
            &self,
            user_id: Uuid,
            status: Option<&str>,
            limit: i64,
        ) -> Result<Vec<PendingApprovalRow>, Error> {
            let rows = match status {
                Some(st) => sqlx::query(
                    "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals \
                     WHERE user_id = $1 AND status = $2 ORDER BY created_at DESC, id DESC LIMIT $3"
                )
                .bind(user_id.to_string())
                .bind(st)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
                None => sqlx::query(
                    "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals \
                     WHERE user_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2"
                )
                .bind(user_id.to_string())
                .bind(limit)
                .fetch_all(&self.pool)
                .await?,
            };
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn decide(
            &self,
            user_id: Uuid,
            id: Uuid,
            status: &str,
        ) -> Result<Option<PendingApprovalRow>, Error> {
            let res = sqlx::query(
                "UPDATE pending_approvals SET status = $1, decided_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $2 AND id = $3 AND status = 'pending'",
            )
            .bind(status)
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE user_id = $1 AND id = $2"
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn record_auto(
            &self,
            user_id: Uuid,
            run_id: Uuid,
            tool_name: &str,
            args_summary: &str,
        ) -> Result<PendingApprovalRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO pending_approvals \
                     (id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by) \
                 VALUES ($1, $2, $3, $4, $5, 'approved', CURRENT_TIMESTAMP, 'scoped_grant')",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(run_id.to_string())
            .bind(tool_name)
            .bind(args_summary)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(
                "SELECT id, user_id, run_id, tool_name, args_summary, status, decided_at, decided_by, created_at FROM pending_approvals WHERE id = $1"
            )
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref()
                .map(row_to_pg)
                .transpose()
                .map(|o| o.expect("pending_approvals row missing after insert"))
        }
    }
}
