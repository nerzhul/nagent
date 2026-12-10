//! Per-user skills repository (plan 1796053196518 phase 1, migration
//! `0026`).
//!
//! Mirrors [`crate::mcp_servers`] in shape: an engine-agnostic
//! [`Skills`] enum that owns the per-engine SQL, and a
//! [`ScopedSkills`] view that drops the `user_id` argument from its
//! per-row methods so a route handler holding a scoped view cannot
//! accidentally touch another user's rows.
//!
//! A skill is user-authored markdown, stored plaintext like
//! `mcp_servers` — never a credential (AGENTS.md §6). Error strings
//! carry the skill name only, never the body.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewSkill, SkillRow};

/// Hard cap on one skill body (plan 1796053196518 §1.2).
pub const MAX_SKILL_BODY_BYTES: usize = 32 * 1024;
/// Hard cap on the one-line description shown in the injected block.
pub const MAX_DESCRIPTION_BYTES: usize = 512;
/// Per-user row cap, so one user cannot inflate every round's context
/// (the skills block is re-sent each round). The operator-tunable
/// `[skills].max_skills_per_user` knob (phase 2) must stay <= this.
pub const MAX_SKILLS_PER_USER: i64 = 64;

/// Slug rule: `[a-z0-9][a-z0-9-_]{0,40}` — a skill name is URL- and
/// LLM-safe by construction (same rule as MCP server / provider
/// names).
pub fn is_valid_skill_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > 41 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn validate_new(req: &NewSkill) -> Result<(), Error> {
    if !is_valid_skill_name(&req.name) {
        return Err(Error::BadRequest(format!(
            "skill name `{}` is not a valid slug (1-41 chars, starts with a lowercase \
             letter or digit, then [a-z0-9-_])",
            req.name
        )));
    }
    if req.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(Error::BadRequest(format!(
            "`description` exceeds {MAX_DESCRIPTION_BYTES} bytes"
        )));
    }
    if req.body.is_empty() {
        return Err(Error::BadRequest("`body` must not be empty".into()));
    }
    if req.body.len() > MAX_SKILL_BODY_BYTES {
        return Err(Error::BadRequest(format!(
            "`body` exceeds {MAX_SKILL_BODY_BYTES} bytes"
        )));
    }
    Ok(())
}

fn conflict_if_unique_violation(err: sqlx::Error, name: &str) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict(format!("a skill named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

#[derive(Debug, Clone)]
pub enum Skills {
    Sqlite(sqlite::SqliteSkills),
    Postgres(postgres::PgSkills),
}

impl Skills {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteSkills::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgSkills::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedSkills {
        ScopedSkills {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
        match self {
            Skills::Sqlite(s) => s.list(user_id).await,
            Skills::Postgres(p) => p.list(user_id).await,
        }
    }

    /// Enabled rows only — the per-round injected block (phase 2) lists
    /// these, ranked against the latest user message.
    pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
        match self {
            Skills::Sqlite(s) => s.list_enabled(user_id).await,
            Skills::Postgres(p) => p.list_enabled(user_id).await,
        }
    }

    /// `Ok(None)` when absent or foreign-owned (the `user_id` filter
    /// makes cross-user rows invisible).
    pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SkillRow>, Error> {
        match self {
            Skills::Sqlite(s) => s.get(user_id, name).await,
            Skills::Postgres(p) => p.get(user_id, name).await,
        }
    }

    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            Skills::Sqlite(s) => s.count(user_id).await,
            Skills::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewSkill) -> Result<SkillRow, Error> {
        match self {
            Skills::Sqlite(s) => s.create(user_id, req).await,
            Skills::Postgres(p) => p.create(user_id, req).await,
        }
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        name: &str,
        req: NewSkill,
    ) -> Result<Option<SkillRow>, Error> {
        match self {
            Skills::Sqlite(s) => s.update(user_id, name, req).await,
            Skills::Postgres(p) => p.update(user_id, name, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, name: &str) -> Result<u64, Error> {
        match self {
            Skills::Sqlite(s) => s.delete(user_id, name).await,
            Skills::Postgres(p) => p.delete(user_id, name).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedSkills {
    inner: Skills,
    user_id: Uuid,
}

impl ScopedSkills {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<SkillRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn list_enabled(&self) -> Result<Vec<SkillRow>, Error> {
        self.inner.list_enabled(self.user_id).await
    }

    pub async fn get(&self, name: &str) -> Result<Option<SkillRow>, Error> {
        self.inner.get(self.user_id, name).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn create(&self, req: NewSkill) -> Result<SkillRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn update(&self, name: &str, req: NewSkill) -> Result<Option<SkillRow>, Error> {
        self.inner.update(self.user_id, name, req).await
    }

    pub async fn delete(&self, name: &str) -> Result<u64, Error> {
        self.inner.delete(self.user_id, name).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<SkillRow, Error> {
    use sqlx::Row;
    Ok(SkillRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        body: row.try_get("body")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        position: row.try_get::<i64, _>("position")?,
        created_at: parse_rfc3339(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_rfc3339(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<SkillRow, Error> {
    use sqlx::Row;
    // The migration declares TEXT/INTEGER columns (portable across
    // engines, like `mcp_servers`), so pg rows decode through the
    // same String/i64 shapes as sqlite.
    Ok(SkillRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        body: row.try_get("body")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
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
    use crate::types::{NewSkill, SkillRow};

    use super::{MAX_SKILLS_PER_USER, conflict_if_unique_violation, row_to_sqlite, validate_new};

    #[derive(Clone, Debug)]
    pub struct SqliteSkills {
        pub pool: SqlitePool,
    }

    impl SqliteSkills {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = ? ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = ? AND enabled != 0 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SkillRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = ? AND name = ?",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM skills WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSkill) -> Result<SkillRow, Error> {
            validate_new(&req)?;
            if self.count(user_id).await? >= MAX_SKILLS_PER_USER {
                return Err(Error::BadRequest(format!(
                    "at most {MAX_SKILLS_PER_USER} skills per user"
                )));
            }
            let id = Uuid::new_v4();
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "INSERT INTO skills (id, user_id, name, description, body, enabled, position) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.body)
            .bind(enabled)
            .bind(req.position)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a skill named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("skills row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewSkill,
        ) -> Result<Option<SkillRow>, Error> {
            validate_new(&req)?;
            let enabled = if req.enabled { 1 } else { 0 };
            let res = sqlx::query(
                "UPDATE skills SET name = ?, description = ?, body = ?, enabled = ?, \
                 position = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND name = ?",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.body)
            .bind(enabled)
            .bind(req.position)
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
            let res = sqlx::query("DELETE FROM skills WHERE user_id = ? AND name = ?")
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
    use crate::types::{NewSkill, SkillRow};

    use super::{MAX_SKILLS_PER_USER, conflict_if_unique_violation, row_to_pg, validate_new};

    #[derive(Clone, Debug)]
    pub struct PgSkills {
        pub pool: PgPool,
    }

    impl PgSkills {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = $1 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<SkillRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = $1 AND enabled <> 0 ORDER BY position ASC, created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn get(&self, user_id: Uuid, name: &str) -> Result<Option<SkillRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, description, body, enabled, position, created_at, updated_at \
                 FROM skills WHERE user_id = $1 AND name = $2",
            )
            .bind(user_id.to_string())
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            let row = sqlx::query("SELECT COUNT(*) AS n FROM skills WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            use sqlx::Row;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn create(&self, user_id: Uuid, req: NewSkill) -> Result<SkillRow, Error> {
            validate_new(&req)?;
            if self.count(user_id).await? >= MAX_SKILLS_PER_USER {
                return Err(Error::BadRequest(format!(
                    "at most {MAX_SKILLS_PER_USER} skills per user"
                )));
            }
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO skills (id, user_id, name, description, body, enabled, position) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.body)
            .bind(if req.enabled { 1 } else { 0 })
            .bind(req.position)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            if res.rows_affected() == 0 {
                return Err(Error::Conflict(format!(
                    "a skill named `{}` already exists",
                    req.name
                )));
            }
            self.get(user_id, &req.name)
                .await?
                .ok_or_else(|| Error::Internal("skills row missing after insert".into()))
        }

        pub async fn update(
            &self,
            user_id: Uuid,
            name: &str,
            req: NewSkill,
        ) -> Result<Option<SkillRow>, Error> {
            validate_new(&req)?;
            let res = sqlx::query(
                "UPDATE skills SET name = $1, description = $2, body = $3, enabled = $4, \
                 position = $5, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = $6 AND name = $7",
            )
            .bind(&req.name)
            .bind(&req.description)
            .bind(&req.body)
            .bind(if req.enabled { 1 } else { 0 })
            .bind(req.position)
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
            let res = sqlx::query("DELETE FROM skills WHERE user_id = $1 AND name = $2")
                .bind(user_id.to_string())
                .bind(name)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }
    }
}
