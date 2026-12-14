//! Per-user dev sandboxes repository (plan 1796759253278, migration
//! `0025_sandboxes`).
//!
//! One row per `(user_id, name)`; `root` is the absolute, canonicalised
//! on-disk directory under the operator `[sandboxes].base_dir`
//! (`<base_dir>/<user_id>/<sandbox_id>`), created by the server store
//! (not by this repo layer — it only persists rows). Every read path is
//! scoped by `user_id` (see [`Sandboxes::for_user`]) so an id belonging
//! to another user is indistinguishable from a missing one.
//!
//! Rows never store file contents (AGENTS.md §6) — only id / name /
//! root / timestamps.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, Clone)]
pub struct SandboxRow {
    pub id: Uuid,
    pub name: String,
    pub root: String,
    pub rules_opt_out: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Fields for [`Sandboxes::create`] — `root` is supplied by the
/// caller after the directory has been created + canonicalised +
/// confined under `base_dir`.
#[derive(Debug, Clone)]
pub struct NewSandbox {
    pub name: String,
    pub root: String,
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
            return Error::Conflict(format!("a sandbox named `{name}` already exists"));
        }
    }
    Error::Database(err)
}

#[derive(Debug, Clone)]
pub enum Sandboxes {
    Sqlite(sqlite::SqliteSandboxes),
    Postgres(postgres::PgSandboxes),
}

impl Sandboxes {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteSandboxes::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgSandboxes::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedSandboxes {
        ScopedSandboxes {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<SandboxRow>, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.list(user_id).await,
            Sandboxes::Postgres(s) => s.list(user_id).await,
        }
    }

    pub async fn get(&self, user_id: Uuid, id: Uuid) -> Result<Option<SandboxRow>, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.get(user_id, id).await,
            Sandboxes::Postgres(s) => s.get(user_id, id).await,
        }
    }

    pub async fn create(&self, user_id: Uuid, req: NewSandbox) -> Result<SandboxRow, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.create(user_id, req).await,
            Sandboxes::Postgres(s) => s.create(user_id, req).await,
        }
    }

    pub async fn rename(
        &self,
        user_id: Uuid,
        id: Uuid,
        name: &str,
    ) -> Result<Option<SandboxRow>, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.rename(user_id, id, name).await,
            Sandboxes::Postgres(s) => s.rename(user_id, id, name).await,
        }
    }

    /// Per-sandbox opt-out for the project-rules injection (migration
    /// 0036, plan 1797985400000 H5). Returns the updated row, or
    /// `Ok(None)` for a foreign / unknown id.
    pub async fn set_rules_opt_out(
        &self,
        user_id: Uuid,
        id: Uuid,
        opt_out: bool,
    ) -> Result<Option<SandboxRow>, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.set_rules_opt_out(user_id, id, opt_out).await,
            Sandboxes::Postgres(s) => s.set_rules_opt_out(user_id, id, opt_out).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.delete(user_id, id).await,
            Sandboxes::Postgres(s) => s.delete(user_id, id).await,
        }
    }

    pub async fn roots_for_user(&self, user_id: Uuid) -> Result<Vec<String>, Error> {
        match self {
            Sandboxes::Sqlite(s) => s.roots_for_user(user_id).await,
            Sandboxes::Postgres(s) => s.roots_for_user(user_id).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedSandboxes {
    inner: Sandboxes,
    user_id: Uuid,
}

impl ScopedSandboxes {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<SandboxRow>, Error> {
        self.inner.list(self.user_id).await
    }

    /// Ownership-checked lookup: a sandbox id belonging to another
    /// user returns `Ok(None)` exactly like an unknown id.
    pub async fn get(&self, id: Uuid) -> Result<Option<SandboxRow>, Error> {
        self.inner.get(self.user_id, id).await
    }

    /// Ownership-checked resolve used by the LLM proxy and the
    /// task-run path (plan 1796759253278 §3.3 `resolve_for_chat`).
    pub async fn resolve(&self, id: Uuid) -> Result<Option<SandboxRow>, Error> {
        self.get(id).await
    }

    pub async fn create(&self, req: NewSandbox) -> Result<SandboxRow, Error> {
        self.inner.create(self.user_id, req).await
    }

    pub async fn rename(&self, id: Uuid, name: &str) -> Result<Option<SandboxRow>, Error> {
        self.inner.rename(self.user_id, id, name).await
    }

    pub async fn set_rules_opt_out(
        &self,
        id: Uuid,
        opt_out: bool,
    ) -> Result<Option<SandboxRow>, Error> {
        self.inner
            .set_rules_opt_out(self.user_id, id, opt_out)
            .await
    }

    pub async fn delete(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, id).await
    }

    pub async fn roots(&self) -> Result<Vec<String>, Error> {
        self.inner.roots_for_user(self.user_id).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<SandboxRow, Error> {
    use sqlx::Row;
    Ok(SandboxRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        root: row.try_get("root")?,
        rules_opt_out: row.try_get::<i64, _>("rules_opt_out")? != 0,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<SandboxRow, Error> {
    use sqlx::Row;
    // `id` is TEXT in both dialects (house style for migration-0020+
    // tables), so parse from the string form.
    Ok(SandboxRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        name: row.try_get("name")?,
        root: row.try_get("root")?,
        rules_opt_out: row.try_get::<i64, _>("rules_opt_out")? != 0,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::sandboxes::{NewSandbox, SandboxRow, conflict_if_unique_violation, row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteSandboxes {
        pub pool: SqlitePool,
    }

    impl SqliteSandboxes {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SandboxRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, root, rules_opt_out, created_at, updated_at FROM sandboxes \
                 WHERE user_id = ? ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_sqlite).collect()
        }

        pub async fn get(&self, user_id: Uuid, id: Uuid) -> Result<Option<SandboxRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, root, rules_opt_out, created_at, updated_at FROM sandboxes \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewSandbox) -> Result<SandboxRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO sandboxes (id, user_id, name, root, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.root)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            self.get(user_id, id)
                .await?
                .ok_or_else(|| Error::Internal("sandboxes row missing after insert".into()))
        }

        pub async fn rename(
            &self,
            user_id: Uuid,
            id: Uuid,
            name: &str,
        ) -> Result<Option<SandboxRow>, Error> {
            let res = sqlx::query(
                "UPDATE sandboxes SET name = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(name)
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, id).await
        }

        pub async fn set_rules_opt_out(
            &self,
            user_id: Uuid,
            id: Uuid,
            opt_out: bool,
        ) -> Result<Option<SandboxRow>, Error> {
            let res = sqlx::query(
                "UPDATE sandboxes SET rules_opt_out = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(i64::from(opt_out))
            .bind(user_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM sandboxes WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn roots_for_user(&self, user_id: Uuid) -> Result<Vec<String>, Error> {
            let rows = sqlx::query("SELECT root FROM sandboxes WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            use sqlx::Row;
            rows.iter()
                .map(|r| r.try_get::<String, _>("root").map_err(Error::Database))
                .collect()
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::sandboxes::{NewSandbox, SandboxRow, conflict_if_unique_violation, row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgSandboxes {
        pub pool: PgPool,
    }

    impl PgSandboxes {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<SandboxRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, name, root, rules_opt_out, created_at, updated_at FROM sandboxes \
                 WHERE user_id = $1 ORDER BY created_at ASC",
            )
            .bind(user_id.to_string())
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_pg).collect()
        }

        pub async fn get(&self, user_id: Uuid, id: Uuid) -> Result<Option<SandboxRow>, Error> {
            let row = sqlx::query(
                "SELECT id, name, root, rules_opt_out, created_at, updated_at FROM sandboxes \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn create(&self, user_id: Uuid, req: NewSandbox) -> Result<SandboxRow, Error> {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO sandboxes (id, user_id, name, root, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, NOW(), NOW())",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.root)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, &req.name))?;
            self.get(user_id, id)
                .await?
                .ok_or_else(|| Error::Internal("sandboxes row missing after insert".into()))
        }

        pub async fn rename(
            &self,
            user_id: Uuid,
            id: Uuid,
            name: &str,
        ) -> Result<Option<SandboxRow>, Error> {
            let res = sqlx::query(
                "UPDATE sandboxes SET name = $3, updated_at = NOW() \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .bind(name)
            .execute(&self.pool)
            .await
            .map_err(|e| conflict_if_unique_violation(e, name))?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, id).await
        }

        pub async fn set_rules_opt_out(
            &self,
            user_id: Uuid,
            id: Uuid,
            opt_out: bool,
        ) -> Result<Option<SandboxRow>, Error> {
            let res = sqlx::query(
                "UPDATE sandboxes SET rules_opt_out = $3, updated_at = NOW() \
                 WHERE user_id = $1 AND id = $2",
            )
            .bind(user_id.to_string())
            .bind(id.to_string())
            .bind(i64::from(opt_out))
            .execute(&self.pool)
            .await?;
            if res.rows_affected() == 0 {
                return Ok(None);
            }
            self.get(user_id, id).await
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM sandboxes WHERE user_id = $1 AND id = $2")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected() as u64)
        }

        pub async fn roots_for_user(&self, user_id: Uuid) -> Result<Vec<String>, Error> {
            let rows = sqlx::query("SELECT root FROM sandboxes WHERE user_id = $1")
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            use sqlx::Row;
            rows.iter()
                .map(|r| r.try_get::<String, _>("root").map_err(Error::Database))
                .collect()
        }
    }
}
