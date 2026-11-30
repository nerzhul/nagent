//! Per-user registered MCP servers repository (plan 1796030114001
//! phase 2).
//!
//! Mirrors [`crate::saved_prompts`] in shape: an engine-agnostic
//! [`McpServers`] enum that owns the per-engine SQL, and a
//! [`ScopedMcpServers`] view that drops the `user_id` argument from
//! its per-row methods so a route handler holding a scoped view
//! cannot accidentally touch another user's rows.
//!
//! The bearer token for a server is NOT stored here — it lives in
//! the credentials vault under service `mcp_<name>`, field
//! `access_token` (AGENTS.md §6). This table only carries the
//! endpoint URL + policy knobs.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{McpServerRow, NewMcpServer};

/// Map a sqlx unique-constraint violation to [`Error::Conflict`]
/// (same detection as `saved_prompts::conflict_if_unique_violation`).
fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("an MCP server named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

/// Max length of the endpoint URL accepted by the HTTP layer.
pub const MAX_MCP_URL_BYTES: usize = 2048;

#[derive(Debug, Clone)]
pub enum McpServers {
    Sqlite(sqlite::SqliteMcpServers),
    Postgres(postgres::PgMcpServers),
}

impl McpServers {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteMcpServers::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgMcpServers::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedMcpServers {
        ScopedMcpServers {
            inner: self.clone(),
            user_id,
        }
    }

    /// Every row across all users, as `(user_id, row)` pairs — used
    /// at boot to re-register per-user MCP agents after a restart
    /// (plan 1796030114001: without it, a restart silently drops all
    /// per-user `mcp_*` agents until the next CRUD call).
    pub async fn list_all(&self) -> Result<Vec<(Uuid, McpServerRow)>, Error> {
        match self {
            McpServers::Sqlite(s) => s.list_all().await,
            McpServers::Postgres(p) => p.list_all().await,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<McpServerRow>, Error> {
        match self {
            McpServers::Sqlite(s) => s.list(user_id).await,
            McpServers::Postgres(s) => s.list(user_id).await,
        }
    }

    /// `Ok(None)` when absent or foreign-owned (the `user_id` filter
    /// makes cross-user rows invisible).
    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<McpServerRow>, Error> {
        match self {
            McpServers::Sqlite(s) => s.get(user_id, name).await,
            McpServers::Postgres(s) => s.get(user_id, name).await,
        }
    }

    /// Count the caller's servers (used by the per-user cap).
    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            McpServers::Sqlite(s) => s.count(user_id).await,
            McpServers::Postgres(s) => s.count(user_id).await,
        }
    }

    /// Returns [`Error::Conflict`] when the name is already taken.
    pub async fn create(&self, user_id: Uuid, req: NewMcpServer) -> Result<McpServerRow, Error> {
        match self {
            McpServers::Sqlite(s) => s.create(user_id, req).await,
            McpServers::Postgres(s) => s.create(user_id, req).await,
        }
    }

    /// Replace the server named `name`. `Ok(None)` when absent or
    /// foreign-owned.
    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewMcpServer,
    ) -> Result<Option<McpServerRow>, Error> {
        match self {
            McpServers::Sqlite(s) => s.update(user_id, name, req).await,
            McpServers::Postgres(s) => s.update(user_id, name, req).await,
        }
    }

    /// Delete the server named `name`. Returns the rows removed
    /// (0 = absent or foreign-owned).
    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            McpServers::Sqlite(s) => s.delete(user_id, name).await,
            McpServers::Postgres(s) => s.delete(user_id, name).await,
        }
    }
}

/// Per-user scoped view over [`McpServers`].
#[derive(Debug, Clone)]
pub struct ScopedMcpServers {
    inner: McpServers,
    user_id: Uuid,
}

impl ScopedMcpServers {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<McpServerRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<McpServerRow>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewMcpServer) -> Result<McpServerRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        name: &str,
        req: NewMcpServer,
    ) -> Result<Option<McpServerRow>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<McpServerRow, Error> {
    use sqlx::Row;
    Ok(McpServerRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        url: row.try_get("url")?,
        auth_kind: row.try_get("auth_kind")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        tool_allowlist: row.try_get("tool_allowlist")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<McpServerRow, Error> {
    use sqlx::Row;
    // The migration declares TEXT/INTEGER columns (portable across
    // engines, like saved_prompts), so pg rows decode through the
    // same String/i64 shapes as sqlite.
    Ok(McpServerRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        url: row.try_get("url")?,
        auth_kind: row.try_get("auth_kind")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        tool_allowlist: row.try_get("tool_allowlist")?,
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
    use crate::types::{McpServerRow, NewMcpServer};

    use super::{conflict_if_unique_violation, row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteMcpServers {
        pub pool: SqlitePool,
    }

    impl SqliteMcpServers {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<McpServerRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers WHERE user_id = ? ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn list_all(&self) -> Result<Vec<(Uuid, McpServerRow)>, Error> {
            use sqlx::Row;
            let rows = sqlx::query(
                "SELECT user_id, id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers ORDER BY created_at ASC",
            )
            .fetch_all(&self.pool)
            .await?;
            rows.iter()
                .map(|row| {
                    let uid = Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?;
                    Ok((uid, row_to_sqlite(row)?))
                })
                .collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<McpServerRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM mcp_servers WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewMcpServer,
        ) -> Result<McpServerRow, Error> {
            let id = Uuid::new_v4();
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "INSERT INTO mcp_servers (id, user_id, name, url, auth_kind, enabled, tool_allowlist) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.url)
            .bind(&req.auth_kind)
            .bind(enabled)
            .bind(&req.tool_allowlist)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "an MCP server named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("mcp_servers row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewMcpServer,
        ) -> Result<Option<McpServerRow>, Error> {
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "UPDATE mcp_servers SET name = ?, url = ?, auth_kind = ?, enabled = ?, \
                 tool_allowlist = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(&req.url)
            .bind(&req.auth_kind)
            .bind(enabled)
            .bind(&req.tool_allowlist)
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
            let res = sqlx::query("DELETE FROM mcp_servers WHERE user_id = ? AND name = ?")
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
    use crate::types::{McpServerRow, NewMcpServer};

    use super::{conflict_if_unique_violation, row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgMcpServers {
        pub pool: PgPool,
    }

    impl PgMcpServers {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<McpServerRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers WHERE user_id = $1 ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn list_all(&self) -> Result<Vec<(Uuid, McpServerRow)>, Error> {
            use sqlx::Row;
            let rows = sqlx::query(
                "SELECT user_id, id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers ORDER BY created_at ASC",
            )
            .fetch_all(&self.pool)
            .await?;
            rows.iter()
                .map(|row| {
                    let uid = Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?;
                    Ok((uid, row_to_pg(row)?))
                })
                .collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<McpServerRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, url, auth_kind, enabled, tool_allowlist, created_at, updated_at \
                 FROM mcp_servers WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM mcp_servers WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewMcpServer,
        ) -> Result<McpServerRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO mcp_servers (id, user_id, name, url, auth_kind, enabled, tool_allowlist) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.url)
            .bind(&req.auth_kind)
            .bind(if req.enabled { 1 } else { 0 })
            .bind(&req.tool_allowlist)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "an MCP server named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("mcp_servers row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewMcpServer,
        ) -> Result<Option<McpServerRow>, Error> {
            let res = sqlx::query(
                "UPDATE mcp_servers SET name = $1, url = $2, auth_kind = $3, enabled = $4, \
                 tool_allowlist = $5, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $6 AND name = $7",
            )
            .bind(&req.name)
            .bind(&req.url)
            .bind(&req.auth_kind)
            .bind(if req.enabled { 1 } else { 0 })
            .bind(&req.tool_allowlist)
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
            let res = sqlx::query("DELETE FROM mcp_servers WHERE user_id = $1 AND name = $2")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
