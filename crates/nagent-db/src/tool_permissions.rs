//! Per-user tool permission grants repository (plan 1796470390095,
//! HL2 scoped grants per P0-1 / migration 0046).
//!
//! Mirrors [`crate::mcp_servers`] in shape: an engine-agnostic
//! [`ToolPermissions`] enum that owns the per-engine SQL, and a
//! [`ScopedToolPermissions`] view that drops the `user_id` argument
//! from its per-row methods so a route handler holding a scoped view
//! cannot accidentally touch another user's rows.
//!
//! Two kinds of rows share the table:
//!
//! - **permanent** (`task_id IS NULL`): the user clicked "Toujours
//!   autoriser" on the tool-approval card and the tool loop skips the
//!   confirmation card for that tool on every future session. The
//!   `list` / `has` / `grant` / `revoke` methods operate on this
//!   surface ONLY — a scoped grant must never leak into it (the chat
//!   tool loop treats every listed tool as permanently allowed).
//! - **scoped** (`task_id` set, HL2): would auto-approve one tool
//!   for one task's blueprint runs only, revoked with the task
//!   (`ON DELETE CASCADE`). No product surface creates them in v1
//!   (operator decision 2026-12-16: PR creation stays a human-gated
//!   blueprint output node) — the machinery is the foundation the
//!   schedule autonomy levels (l3) and the factory board wire into.
//!   `grant_scoped` / `revoke_scoped` / `has_scoped` are the only
//!   entry points; [`arg_pattern_matches`] defines the v1 argument
//!   matching.
//!
//! The row carries only the snake_case agent name — no credential
//! ever lands here (AGENTS.md §6).

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::ToolPermissionRow;

/// Scoped-grant argument matching (HL2, migration `0046`): `None`
/// matches any args; `Some("key=value")` matches when the call's
/// string arg `key` equals `value` exactly. A pattern that is not
/// `key=value` matches nothing — scoped grants are security-relevant,
/// so a malformed pattern fails closed. v1 is exact match; glob
/// support is deferred.
pub fn arg_pattern_matches(args: &serde_json::Value, pattern: Option<&str>) -> bool {
    let Some(pattern) = pattern else {
        return true;
    };
    let Some((key, value)) = pattern.split_once('=') else {
        return false;
    };
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .is_some_and(|v| v == value)
}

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

    pub fn for_user(&self, user_id: Uuid) -> ScopedToolPermissions {
        ScopedToolPermissions {
            inner: self.clone(),
            user_id,
        }
    }

    /// Permanent grants only (`task_id IS NULL`) — a scoped grant
    /// must never surface in the chat tool loop's allow set.
    pub async fn list(&self, user_id: Uuid) -> Result<Vec<ToolPermissionRow>, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.list(user_id).await,
            ToolPermissions::Postgres(p) => p.list(user_id).await,
        }
    }

    /// Permanent grant check (`task_id IS NULL`).
    pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.has(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.has(user_id, tool_name).await,
        }
    }

    /// Insert a permanent grant. Idempotent: returns `Ok(true)` when
    /// a new row was inserted, `Ok(false)` when the grant already
    /// existed (the permanent partial unique index + `ON CONFLICT DO
    /// NOTHING`).
    pub async fn grant(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.grant(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.grant(user_id, tool_name).await,
        }
    }

    /// Delete the permanent grant for `tool_name` (scoped rows are
    /// untouched — they die with their task). Returns the rows removed
    /// (0 = absent or foreign-owned).
    pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.revoke(user_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.revoke(user_id, tool_name).await,
        }
    }

    /// Insert a scoped grant (HL2): auto-approve `tool_name` for
    /// `task_id`'s runs only. Idempotent. `arg_pattern` follows
    /// [`arg_pattern_matches`] (`None` = any args).
    pub async fn grant_scoped(
        &self,
        user_id: Uuid,
        task_id: Uuid,
        tool_name: &str,
        arg_pattern: Option<&str>,
    ) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => {
                s.grant_scoped(user_id, task_id, tool_name, arg_pattern)
                    .await
            }
            ToolPermissions::Postgres(p) => {
                p.grant_scoped(user_id, task_id, tool_name, arg_pattern)
                    .await
            }
        }
    }

    /// Delete the scoped grants for one (task, tool). Returns the rows
    /// removed (0 = absent or foreign-owned).
    pub async fn revoke_scoped(
        &self,
        user_id: Uuid,
        task_id: Uuid,
        tool_name: &str,
    ) -> Result<u64, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.revoke_scoped(user_id, task_id, tool_name).await,
            ToolPermissions::Postgres(p) => p.revoke_scoped(user_id, task_id, tool_name).await,
        }
    }

    /// Scoped grant check: any scoped row for (user, task, tool) whose
    /// `arg_pattern` matches `args` per [`arg_pattern_matches`].
    pub async fn has_scoped(
        &self,
        user_id: Uuid,
        task_id: Uuid,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<bool, Error> {
        match self {
            ToolPermissions::Sqlite(s) => s.has_scoped(user_id, task_id, tool_name, args).await,
            ToolPermissions::Postgres(p) => p.has_scoped(user_id, task_id, tool_name, args).await,
        }
    }
}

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

    pub async fn grant_scoped(
        &self,
        task_id: Uuid,
        tool_name: &str,
        arg_pattern: Option<&str>,
    ) -> Result<bool, Error> {
        self.inner
            .grant_scoped(self.user_id, task_id, tool_name, arg_pattern)
            .await
    }

    pub async fn revoke_scoped(&self, task_id: Uuid, tool_name: &str) -> Result<u64, Error> {
        self.inner
            .revoke_scoped(self.user_id, task_id, tool_name)
            .await
    }

    pub async fn has_scoped(
        &self,
        task_id: Uuid,
        tool_name: &str,
        args: &serde_json::Value,
    ) -> Result<bool, Error> {
        self.inner
            .has_scoped(self.user_id, task_id, tool_name, args)
            .await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<ToolPermissionRow, Error> {
    use sqlx::Row;
    Ok(ToolPermissionRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        tool_name: row.try_get("tool_name")?,
        task_id: row
            .try_get::<Option<String>, _>("task_id")?
            .and_then(|s| Uuid::parse_str(&s).ok()),
        arg_pattern: row.try_get::<Option<String>, _>("arg_pattern")?,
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
        task_id: row
            .try_get::<Option<String>, _>("task_id")?
            .and_then(|s| Uuid::parse_str(&s).ok()),
        arg_pattern: row.try_get::<Option<String>, _>("arg_pattern")?,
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
                "SELECT id, tool_name, task_id, arg_pattern, created_at FROM tool_permissions \
                 WHERE user_id = ? AND task_id IS NULL ORDER BY created_at DESC, id ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM tool_permissions \
                 WHERE user_id = ? AND tool_name = ? AND task_id IS NULL",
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
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM tool_permissions WHERE user_id = ? AND tool_name = ? AND task_id IS NULL",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn grant_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
            arg_pattern: Option<&str>,
        ) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT INTO tool_permissions (id, user_id, tool_name, task_id, arg_pattern) \
                 VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .bind(arg_pattern)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM tool_permissions WHERE user_id = ? AND tool_name = ? AND task_id = ?",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn has_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
            args: &serde_json::Value,
        ) -> Result<bool, Error> {
            let rows = sqlx::query(
                "SELECT id, tool_name, task_id, arg_pattern, created_at FROM tool_permissions \
                 WHERE user_id = ? AND tool_name = ? AND task_id = ?",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            Ok(rows
                .iter()
                .map(row_to_sqlite)
                .collect::<Result<Vec<_>, _>>()?
                .iter()
                .any(|r| super::arg_pattern_matches(args, r.arg_pattern.as_deref())))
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
                "SELECT id, tool_name, task_id, arg_pattern, created_at FROM tool_permissions \
                 WHERE user_id = $1 AND task_id IS NULL ORDER BY created_at DESC, id ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn has(&self, user_id: Uuid, tool_name: &str) -> Result<bool, Error> {
            let row = sqlx::query(
                "SELECT COUNT(*) AS n FROM tool_permissions \
                 WHERE user_id = $1 AND tool_name = $2 AND task_id IS NULL",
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
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke(&self, user_id: Uuid, tool_name: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM tool_permissions WHERE user_id = $1 AND tool_name = $2 AND task_id IS NULL",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn grant_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
            arg_pattern: Option<&str>,
        ) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT INTO tool_permissions (id, user_id, tool_name, task_id, arg_pattern) \
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .bind(arg_pattern)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn revoke_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM tool_permissions WHERE user_id = $1 AND tool_name = $2 AND task_id = $3",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn has_scoped(
            &self,
            user_id: Uuid,
            task_id: Uuid,
            tool_name: &str,
            args: &serde_json::Value,
        ) -> Result<bool, Error> {
            let rows = sqlx::query(
                "SELECT id, tool_name, task_id, arg_pattern, created_at FROM tool_permissions \
                 WHERE user_id = $1 AND tool_name = $2 AND task_id = $3",
            )
            .bind(user_id.to_string())
            .bind(tool_name)
            .bind(task_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            Ok(rows
                .iter()
                .map(row_to_pg)
                .collect::<Result<Vec<_>, _>>()?
                .iter()
                .any(|r| super::arg_pattern_matches(args, r.arg_pattern.as_deref())))
        }
    }
}
