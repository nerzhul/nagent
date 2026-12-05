//! Per-user permanently-allowed tools repository (plan 1796470390095).
//!
//! Mirrors [`crate::mcp_servers`] in shape: an engine-agnostic
//! [`ToolPermissions`] enum that owns the per-engine SQL, and a
//! [`ScopedToolPermissions`] view that drops the `user_id` argument
//! from its per-row methods so a route handler holding a scoped view
//! cannot accidentally touch another user's rows.
//!
//! A row means the user clicked "Toujours autoriser" on the
//! tool-approval card and the tool loop skips the confirmation card
//! for that tool on every future session, across server restarts.
//! The row carries only the snake_case agent name — no credential
//! ever lands here (AGENTS.md §6).

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::ToolPermissionRow;

#[derive(Debug, Clone)]
pub enum ToolPermissions {
    Sqlite(sqlite::SqliteToolPermissions),
    Postgres(postgres::PgToolPermissions),
}

impl ToolPermissions {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteToolPermissions::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgToolPermissions::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedToolPermissions {
        ScopedToolPermissions {
            inner: self.clone(),
            user_id,
        }
    }

    /// Every permanently-allowed tool of the user, newest first.
    pub async fn list(&self, user_id: Uuid) -> Result<Vec<ToolPermissionRow>, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.list(user_id).await,
            ToolPermissions::Postgres(p) => p.list(user_id).await,
        }
    }

    /// `true` iff the user has a permanent grant for `tool_name`.
    pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.has(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.has(user_id, tool_name).await,
        }
    }

    /// Insert a permanent grant. Idempotent: returns `Ok(true)` when
    /// a new row was inserted, `Ok(false)` when the grant already
    /// existed (`UNIQUE(user_id, tool_name)` + `ON CONFLICT DO
    /// NOTHING`).
    pub async fn grant(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.grant(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.grant(user_id, tool_name).await,
        }
    }

    /// Delete the grant for `tool_name`. Returns the rows removed
    /// (0 = absent or foreign-owned).
    pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.revoke(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.revoke(user_id, tool_name).await,
        }
    }
}

/// Per-user scoped view over [`ToolPermissions`].
#[derive(Debug, Clone)]
pub struct ScopedToolPermissions {
    inner: ToolPermissions,
    user_id: Uuid,
}

impl ScopedToolPermissions {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<ToolPermissionRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn has(&self, tool_name: &str) -> Result<bool, Error> {
        self.inner.has(self.user_id, tool_name).await
    }

    pub async fn grant(&self, tool_name: &str) -> Result<bool, Error> {
        self.inner.grant(self.user_id, tool_name).await
    }

    pub async fn revoke(&self, tool_name: &str) -> Result<u64, Error> {
        self.inner.revoke(self.user_id, tool_name).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<ToolPermissionRow, Error> {
    use sqlx::Row;
    Ok(ToolPermissionRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        tool_name: row.try_get("tool_name")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<ToolPermissionRow, Error> {
    use sqlx::Row;
    // The migration declares TEXT columns (portable across engines,
    // like `mcp_servers`), so pg rows decode through the same String
    // shape as sqlite.
    Ok(ToolPermissionRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        tool_name: row.try_get("tool_name")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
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
    use crate::types::ToolPermissionRow;

    use super::row_to_sqlite;

    #[derive(Clone, Debug)]
    pub struct SqliteToolPermissions {
        pub pool: SqlitePool,
    }

    impl SqliteToolPermissions {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<ToolPermissionRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, tool_name, created_at FROM tool_permissions WHERE user_id = ? \
                 ORDER BY created_at DESC, id ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM tool_permissions WHERE user_id = ? AND tool_name = ?",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .fetch_one(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")? > 0)
        }

        pub async fn grant(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT INTO tool_permissions (id, user_id, tool_name) VALUES (?, ?, ?) \
                 ON CONFLICT (user_id, tool_name) DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
            let res =
                sqlx::query("DELETE FROM tool_permissions WHERE user_id = ? AND tool_name = ?")
                    .bind(user_id.to_string())
                    .bind(tool_name)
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
    use crate::types::ToolPermissionRow;

    use super::row_to_pg;

    #[derive(Clone, Debug)]
    pub struct PgToolPermissions {
        pub pool: PgPool,
    }

    impl PgToolPermissions {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<ToolPermissionRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, tool_name, created_at FROM tool_permissions WHERE user_id = $1 \
                 ORDER BY created_at DESC, id ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM tool_permissions WHERE user_id = $1 AND tool_name = $2",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .fetch_one(&self.pool)
            .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")? > 0)
        }

        pub async fn grant(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT INTO tool_permissions (id, user_id, tool_name) VALUES ($1, $2, $3) \
                 ON CONFLICT (user_id, tool_name) DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
            let res =
                sqlx::query("DELETE FROM tool_permissions WHERE user_id = $1 AND tool_name = $2")
                    .bind(user_id.to_string())
                    .bind(tool_name)
                    .execute(&self.pool)
                    .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
