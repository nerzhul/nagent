//! Per-user named saved prompts repository (plan 1795894436142).
//!
//! Mirrors [`crate::preferences`] in shape: an engine-agnostic
//! [`SavedPrompts`] enum that owns the per-engine SQL, and a
//! [`ScopedSavedPrompts`] view that drops the `user_id` argument from
//! its per-row methods so a route handler holding a scoped view cannot
//! accidentally touch another user's rows.
//!
//! The `name` column is the slash-command handle (`/name` in the chat
//! composer). The `UNIQUE (user_id, name)` index is the duplicate
//! protection: a second prompt with the same name fails with
//! [`Error::Conflict`], which the HTTP layer maps to `409`.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewSavedPrompt, SavedPrompt};

/// Maximum length of a saved prompt body. Keeps a single row from
/// dominating the list payload; the HTTP layer enforces the same cap.
pub const MAX_PROMPT_BYTES: usize = 64 * 1024;

/// Maximum length of the description.
pub const MAX_DESCRIPTION_BYTES: usize = 512;

/// Slug shape enforced by the HTTP layer: `[a-z0-9][a-z0-9-_]{0,40}`.
/// Kept here so tests can share the exact contract.
pub const MAX_NAME_LEN: usize = 41;

/// True when `name` is a valid slug: lowercase letter or digit first,
/// then lowercase letters, digits, `-` or `_`, at most
/// [`MAX_NAME_LEN`] chars.
pub fn is_valid_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > MAX_NAME_LEN {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Map a sqlx unique-constraint violation to [`Error::Conflict`].
/// sqlite reports SQLITE_CONSTRAINT_UNIQUE (extended code 2067, base
/// message "UNIQUE constraint failed"); postgres reports SQLSTATE
/// 23505. Both engines surface it through `sqlx::Error::Database`.
fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("a prompt named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

#[derive(Debug, Clone)]
pub enum SavedPrompts {
    Sqlite(sqlite::SqliteSavedPrompts),
    Postgres(postgres::PgSavedPrompts),
}

impl SavedPrompts {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteSavedPrompts::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgSavedPrompts::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedSavedPrompts {
        ScopedSavedPrompts {
            inner: self.clone(),
            user_id,
        }
    }

    /// List all prompts for `user_id`, ordered by `position` then
    /// `created_at`.
    pub async fn list(&self, user_id: Uuid) -> Result<Vec<SavedPrompt>, Error> {
        match self {
            SavedPrompts::Sqlite(s) => s.list(user_id).await,
            SavedPrompts::Postgres(s) => s.list(user_id).await,
        }
    }

    /// Fetch one prompt by name. `Ok(None)` when absent (including
    /// another user's row — the filter makes cross-user rows
    /// invisible, so absence and foreign-owned look identical).
    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SavedPrompt>, Error> {
        match self {
            SavedPrompts::Sqlite(s) => s.get(user_id, name).await,
            SavedPrompts::Postgres(s) => s.get(user_id, name).await,
        }
    }

    /// Create a new prompt. Returns [`Error::Conflict`] when the name
    /// is already taken by this user.
    pub async fn create(&self, user_id: Uuid, req: NewSavedPrompt) -> Result<SavedPrompt, Error> {
        match self {
            SavedPrompts::Sqlite(s) => s.create(user_id, req).await,
            SavedPrompts::Postgres(s) => s.create(user_id, req).await,
        }
    }

    /// Replace the prompt named `name`. `Ok(None)` when absent or
    /// foreign-owned; `Err(Conflict)` when the rename collides with
    /// another existing name.
    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewSavedPrompt,
    ) -> Result<Option<SavedPrompt>, Error> {
        match self {
            SavedPrompts::Sqlite(s) => s.update(user_id, name, req).await,
            SavedPrompts::Postgres(s) => s.update(user_id, name, req).await,
        }
    }

    /// Delete the prompt named `name`. Returns the number of rows
    /// removed (0 = absent or foreign-owned).
    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            SavedPrompts::Sqlite(s) => s.delete(user_id, name).await,
            SavedPrompts::Postgres(s) => s.delete(user_id, name).await,
        }
    }
}

/// Per-user scoped view over [`SavedPrompts`]: the `user_id` filter is
/// fixed at construction and every method below omits it.
#[derive(Debug, Clone)]
pub struct ScopedSavedPrompts {
    inner: SavedPrompts,
    user_id: Uuid,
}

impl ScopedSavedPrompts {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<SavedPrompt>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<SavedPrompt>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn create(&self, req: NewSavedPrompt) -> Result<SavedPrompt, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(
        &self,
        name: &str,
        req: NewSavedPrompt,
    ) -> Result<Option<SavedPrompt>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }
}

fn row_to_prompt_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<SavedPrompt, Error> {
    use sqlx::Row;
    Ok(SavedPrompt {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        prompt: row.try_get("prompt")?,
        variables: row.try_get("variables")?,
        position: row.try_get("position")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_prompt_pg(row: &sqlx::postgres::PgRow) -> Result<SavedPrompt, Error> {
    use sqlx::Row;
    Ok(SavedPrompt {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        prompt: row.try_get("prompt")?,
        variables: row.try_get("variables")?,
        position: row.try_get("position")?,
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
    use crate::types::{NewSavedPrompt, SavedPrompt};

    use super::{conflict_if_unique_violation, row_to_prompt_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteSavedPrompts {
        pub pool: SqlitePool,
    }

    impl SqliteSavedPrompts {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SavedPrompt>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, prompt, variables, position, created_at, updated_at \
                 FROM saved_prompts WHERE user_id = ? ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_prompt_sqlite).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SavedPrompt>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, prompt, variables, position, created_at, updated_at \
                 FROM saved_prompts WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_prompt_sqlite).transpose()
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewSavedPrompt,
        ) -> Result<SavedPrompt, Error> {
            let id = Uuid::new_v4();
            // Next position = max + 1 so the tasks-tab list keeps the
            // manual append order stable across creates / deletes.
            let pos: Option<i64> =
                sqlx::query_scalar("SELECT MAX(position) FROM saved_prompts WHERE user_id = ?")
                    .bind(user_id.to_string())
                    .fetch_one(&self.pool)
                    .await?;
            let position = pos.map(|p| p + 1).unwrap_or(0);
            let res = sqlx::query(
                "INSERT INTO saved_prompts \
                    (id, user_id, name, description, prompt, variables, position) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.prompt)
            .bind(&req.variables)
            .bind(position)
            .execute(&self.pool)
            .await;
            match res {
                Ok(_) => {}
                Err(e) => return Err(conflict_if_unique_violation(e, &req.name)),
            }
            // fetch_one on the row we just wrote (RETURNING is not
            // portable to older sqlite builds bundled with sqlx).
            let row = sqlx::query(
                "SELECT id, name, description, prompt, variables, position, created_at, updated_at \
                 FROM saved_prompts WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(&req.name)
            .fetch_one(&self.pool)
            .await?;
            row_to_prompt_sqlite(&row)
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewSavedPrompt,
        ) -> Result<Option<SavedPrompt>, Error> {
            let res = sqlx::query(
                "UPDATE saved_prompts SET name = ?, description = ?, prompt = ?, \
                     variables = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.prompt)
            .bind(&req.variables)
            .bind(user_id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await;
            let affected = match res {
                Ok(r) => r.rows_affected(),
                Err(e) => return Err(conflict_if_unique_violation(e, &req.name)),
            };
            if affected == 0 {
                return Ok(None);
            }
            self.get(user_id, &req.name).await
        }

        pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM saved_prompts WHERE user_id = ? AND name = ?")
                .bind(user_id.to_string())
                .bind(name)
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
    use crate::types::{NewSavedPrompt, SavedPrompt};

    use super::{conflict_if_unique_violation, row_to_prompt_pg};

    #[derive(Clone, Debug)]
    pub struct PgSavedPrompts {
        pub pool: PgPool,
    }

    impl PgSavedPrompts {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SavedPrompt>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, prompt, variables, position, created_at, updated_at \
                 FROM saved_prompts WHERE user_id = $1 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_prompt_pg).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SavedPrompt>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, prompt, variables, position, created_at, updated_at \
                 FROM saved_prompts WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_prompt_pg).transpose()
        }

        pub async fn create(
            &self,
            user_id: Uuid,
            req: NewSavedPrompt,
        ) -> Result<SavedPrompt, Error> {
            let id = Uuid::new_v4();
            let pos: Option<i64> =
                sqlx::query_scalar("SELECT MAX(position) FROM saved_prompts WHERE user_id = $1")
                    .bind(user_id)
                    .fetch_one(&self.pool)
                    .await?;
            let position = pos.map(|p| p + 1).unwrap_or(0);
            let res = sqlx::query(
                "INSERT INTO saved_prompts \
                    (id, user_id, name, description, prompt, variables, position) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7) \
                 RETURNING id, name, description, prompt, variables, position, created_at, updated_at",
            )
            .bind(id)
            .bind(user_id)
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.prompt)
            .bind(&req.variables)
            .bind(position)
            .fetch_one(&self.pool)
            .await;
            match res {
                Ok(row) => row_to_prompt_pg(&row),
                Err(e) => Err(conflict_if_unique_violation(e, &req.name)),
            }
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewSavedPrompt,
        ) -> Result<Option<SavedPrompt>, Error> {
            let res = sqlx::query(
                "UPDATE saved_prompts SET name = $1, description = $2, prompt = $3, \
                     variables = $4, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $5 AND name = $6 \
                 RETURNING id, name, description, prompt, variables, position, created_at, updated_at",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.prompt)
            .bind(&req.variables)
            .bind(user_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await;
            match res {
                Ok(Some(row)) => Ok(Some(row_to_prompt_pg(&row)?)),
                Ok(None) => Ok(None),
                Err(e) => Err(conflict_if_unique_violation(e, &req.name)),
            }
        }

        pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM saved_prompts WHERE user_id = $1 AND name = $2")
                .bind(user_id)
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }
    }
}
