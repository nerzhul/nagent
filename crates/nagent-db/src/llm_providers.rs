//! Per-user LLM providers repository (plan 1796220971384 phase 1).
//!
//! Mirrors [`crate::mcp_servers`] in shape: an engine-agnostic
//! [`LlmProviders`] enum that owns the per-engine SQL, and a
//! [`ScopedLlmProviders`] view that drops the `user_id` argument from
//! its per-row methods so a route handler holding a scoped view
//! cannot accidentally touch another user's rows.
//!
//! The API key for a provider is NOT stored here: it lives in the
//! credentials vault under service `llm_provider_<name>`, field
//! `api_key` (AGENTS.md §6). This table only carries the endpoint URL
//! and the display knobs. The reserved name `internal` belongs to the
//! instance-wide provider configured through `[llm]` / `LLM_*`; it is
//! rejected at the HTTP layer and never stored here.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{LlmProviderRow, NewLlmProvider};

/// Map a sqlx unique-constraint violation to [`Error::Conflict`]
/// (same detection as `mcp_servers::conflict_if_unique_violation`).
fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("an LLM provider named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

/// Max length of a provider base URL accepted by the HTTP layer.
pub const MAX_LLM_PROVIDER_URL_BYTES: usize = 2048;

#[derive(Debug, Clone)]
pub enum LlmProviders {
    Sqlite(sqlite::SqliteLlmProviders),
    Postgres(postgres::PgLlmProviders),
}

impl LlmProviders {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteLlmProviders::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgLlmProviders::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedLlmProviders {
        ScopedLlmProviders {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<LlmProviderRow>, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.list(user_id).await,
            LlmProviders::Postgres(s) => s.list(user_id).await,
        }
    }

    /// `Ok(None)` when absent or foreign-owned (the `user_id` filter
    /// makes cross-user rows invisible).
    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<LlmProviderRow>, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.get(user_id, name).await,
            LlmProviders::Postgres(s) => s.get(user_id, name).await,
        }
    }

    /// Count the caller's providers (used by the per-user cap).
    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.count(user_id).await,
            LlmProviders::Postgres(s) => s.count(user_id).await,
        }
    }

    /// Returns [`Error::Conflict`] when the name is already taken.
    pub async fn create(
        &self,
        user_id: Uuid,
        req: NewLlmProvider,
    ) -> Result<LlmProviderRow, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.create(user_id, req).await,
            LlmProviders::Postgres(s) => s.create(user_id, req).await,
        }
    }

    /// Replace the provider named `name`. `Ok(None)` when absent or
    /// foreign-owned.
    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewLlmProvider,
    ) -> Result<Option<LlmProviderRow>, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.update(user_id, name, req).await,
            LlmProviders::Postgres(s) => s.update(user_id, name, req).await,
        }
    }

    /// Delete the provider named `name`. Returns the rows removed
    /// (0 = absent or foreign-owned).
    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            LlmProviders::Sqlite(s) => s.delete(user_id, name).await,
            LlmProviders::Postgres(s) => s.delete(user_id, name).await,
        }
    }
}

/// Per-user scoped view over [`LlmProviders`].
#[derive(Debug, Clone)]
pub struct ScopedLlmProviders {
    inner: LlmProviders,
    user_id: Uuid,
}

impl ScopedLlmProviders {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<LlmProviderRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<LlmProviderRow>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewLlmProvider) -> Result<LlmProviderRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        name: &str,
        req: NewLlmProvider,
    ) -> Result<Option<LlmProviderRow>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<LlmProviderRow, Error> {
    use sqlx::Row;
    Ok(LlmProviderRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        base_url: row.try_get("base_url")?,
        default_model: row.try_get("default_model")?,
        visible_models: row.try_get("visible_models")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<LlmProviderRow, Error> {
    use sqlx::Row;
    // The migration declares TEXT/INTEGER columns (portable across
    // engines, like mcp_servers), so pg rows decode through the same
    // String/i64 shapes as sqlite.
    Ok(LlmProviderRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        base_url: row.try_get("base_url")?,
        default_model: row.try_get("default_model")?,
        visible_models: row.try_get("visible_models")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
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
    use crate::types::{LlmProviderRow, NewLlmProvider};

    use super::{conflict_if_unique_violation, row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteLlmProviders {
        pub pool: SqlitePool,
    }

    impl SqliteLlmProviders {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<LlmProviderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, kind, base_url, default_model, visible_models, enabled, created_at, updated_at \
                 FROM llm_providers WHERE user_id = ? ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            name: &str,
        ) -> Result<Option<LlmProviderRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, kind, base_url, default_model, visible_models, enabled, created_at, updated_at \
                 FROM llm_providers WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM llm_providers WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewLlmProvider,
        ) -> Result<LlmProviderRow, Error> {
            let id = Uuid::new_v4();
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "INSERT INTO llm_providers (id, user_id, name, kind, base_url, default_model, visible_models, enabled) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.base_url)
            .bind(&req.default_model)
            .bind(&req.visible_models)
            .bind(enabled)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "an LLM provider named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("llm_providers row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewLlmProvider,
        ) -> Result<Option<LlmProviderRow>, Error> {
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "UPDATE llm_providers SET name = ?, kind = ?, base_url = ?, default_model = ?, \
                 visible_models = ?, enabled = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.base_url)
            .bind(&req.default_model)
            .bind(&req.visible_models)
            .bind(enabled)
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
            let res = sqlx::query("DELETE FROM llm_providers WHERE user_id = ? AND name = ?")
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
    use crate::types::{LlmProviderRow, NewLlmProvider};

    use super::{conflict_if_unique_violation, row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgLlmProviders {
        pub pool: PgPool,
    }

    impl PgLlmProviders {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<LlmProviderRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, kind, base_url, default_model, visible_models, enabled, created_at, updated_at \
                 FROM llm_providers WHERE user_id = $1 ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            name: &str,
        ) -> Result<Option<LlmProviderRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, kind, base_url, default_model, visible_models, enabled, created_at, updated_at \
                 FROM llm_providers WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM llm_providers WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewLlmProvider,
        ) -> Result<LlmProviderRow, Error> {
            let id = Uuid::new_v4();
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "INSERT INTO llm_providers (id, user_id, name, kind, base_url, default_model, visible_models, enabled) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.base_url)
            .bind(&req.default_model)
            .bind(&req.visible_models)
            .bind(enabled)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "an LLM provider named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("llm_providers row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewLlmProvider,
        ) -> Result<Option<LlmProviderRow>, Error> {
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "UPDATE llm_providers SET name = $1, kind = $2, base_url = $3, default_model = $4, \
                 visible_models = $5, enabled = $6, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $7 AND name = $8",
            )
            .bind(&req.name)
            .bind(&req.kind)
            .bind(&req.base_url)
            .bind(&req.default_model)
            .bind(&req.visible_models)
            .bind(enabled)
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
            let res = sqlx::query("DELETE FROM llm_providers WHERE user_id = $1 AND name = $2")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
