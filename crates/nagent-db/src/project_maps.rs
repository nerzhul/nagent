//! Per-user cached project maps (plan 1797854520000 phase 2 H2,
//! migration `0033`). One row per `(user_id, canonical project_root)`;
//! every access is `for_user`-scoped so another user's root is
//! indistinguishable from a missing one. The JSON bodies carry only
//! the user's own sandbox paths and detected commands — never a
//! credential, never file contents (AGENTS.md §6).

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::schedules::parse_ts;
use crate::types::{NewProjectMap, ProjectMapRow};

#[derive(Debug, Clone)]
pub enum ProjectMaps {
    Sqlite(sqlite::SqliteProjectMaps),
    Postgres(postgres::PgProjectMaps),
}

impl ProjectMaps {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteProjectMaps::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgProjectMaps::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedProjectMaps {
        ScopedProjectMaps {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn get(
        &self,
        user_id: Uuid,
        project_root: &str,
    ) -> Result<Option<ProjectMapRow>, Error> {
        match self {
            ProjectMaps::Sqlite(s) => s.get(user_id, project_root).await,
            ProjectMaps::Postgres(p) => p.get(user_id, project_root).await,
        }
    }

    pub async fn put(&self, user_id: Uuid, req: NewProjectMap) -> Result<ProjectMapRow, Error> {
        match self {
            ProjectMaps::Sqlite(s) => s.put(user_id, req).await,
            ProjectMaps::Postgres(p) => p.put(user_id, req).await,
        }
    }

    /// Drop every cached map whose project root sits under
    /// `root_prefix` (sandbox deletion). Prefix match via `substr` so
    /// LIKE wildcards in the path are inert.
    pub async fn delete_under(&self, user_id: Uuid, root_prefix: &str) -> Result<u64, Error> {
        match self {
            ProjectMaps::Sqlite(s) => s.delete_under(user_id, root_prefix).await,
            ProjectMaps::Postgres(p) => p.delete_under(user_id, root_prefix).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedProjectMaps {
    inner: ProjectMaps,
    user_id: Uuid,
}

impl ScopedProjectMaps {
    pub async fn get(&self, project_root: &str) -> Result<Option<ProjectMapRow>, Error> {
        self.inner.get(self.user_id, project_root).await
    }

    pub async fn put(&self, req: NewProjectMap) -> Result<ProjectMapRow, Error> {
        self.inner.put(self.user_id, req).await
    }

    pub async fn delete_under(&self, root_prefix: &str) -> Result<u64, Error> {
        self.inner.delete_under(self.user_id, root_prefix).await
    }
}

fn row_to_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<ProjectMapRow, Error> {
    use sqlx::Row;
    Ok(ProjectMapRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        project_root: row.try_get("project_root")?,
        repo: row.try_get("repo")?,
        ecosystem: row.try_get("ecosystem")?,
        map: row.try_get("map")?,
        manifests: row.try_get("manifests")?,
        detected_at: parse_ts(&row.try_get::<String, _>("detected_at")?),
        expires_at: parse_ts(&row.try_get::<String, _>("expires_at")?),
    })
}

fn row_to_pg(row: &sqlx::postgres::PgRow) -> Result<ProjectMapRow, Error> {
    use sqlx::Row;
    Ok(ProjectMapRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        project_root: row.try_get("project_root")?,
        repo: row.try_get("repo")?,
        ecosystem: row.try_get("ecosystem")?,
        map: row.try_get("map")?,
        manifests: row.try_get("manifests")?,
        detected_at: parse_ts(&row.try_get::<String, _>("detected_at")?),
        expires_at: parse_ts(&row.try_get::<String, _>("expires_at")?),
    })
}

const SELECT_BY_ROOT_SQLITE: &str = concat!(
    "SELECT ",
    "id, user_id, project_root, repo, ecosystem, map, manifests, detected_at, expires_at",
    " FROM project_maps WHERE user_id = ? AND project_root = ?"
);
const SELECT_BY_ROOT_PG: &str = concat!(
    "SELECT ",
    "id, user_id, project_root, repo, ecosystem, map, manifests, detected_at, expires_at",
    " FROM project_maps WHERE user_id = $1 AND project_root = $2"
);

pub(crate) mod sqlite {
    use chrono::{Duration, Utc};
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewProjectMap, ProjectMapRow};

    use super::{SELECT_BY_ROOT_SQLITE, row_to_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteProjectMaps {
        pub pool: SqlitePool,
    }

    impl SqliteProjectMaps {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            project_root: &str,
        ) -> Result<Option<ProjectMapRow>, Error> {
            let row = sqlx::query(SELECT_BY_ROOT_SQLITE)
                .bind(user_id.to_string())
                .bind(project_root)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_sqlite).transpose()
        }

        pub async fn put(&self, user_id: Uuid, req: NewProjectMap) -> Result<ProjectMapRow, Error> {
            let id = Uuid::new_v4().to_string();
            let now = Utc::now();
            let detected_at = now.to_rfc3339();
            let expires_at = (now + Duration::seconds(req.ttl_secs)).to_rfc3339();
            sqlx::query(
                "INSERT INTO project_maps (id, user_id, project_root, repo, ecosystem, map, manifests, detected_at, expires_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (user_id, project_root) DO UPDATE SET \
                 repo = excluded.repo, ecosystem = excluded.ecosystem, map = excluded.map, \
                 manifests = excluded.manifests, detected_at = excluded.detected_at, expires_at = excluded.expires_at",
            )
            .bind(&id)
            .bind(user_id.to_string())
            .bind(&req.project_root)
            .bind(&req.repo)
            .bind(&req.ecosystem)
            .bind(&req.map)
            .bind(&req.manifests)
            .bind(&detected_at)
            .bind(&expires_at)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(SELECT_BY_ROOT_SQLITE)
                .bind(user_id.to_string())
                .bind(&req.project_root)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref()
                .map(row_to_sqlite)
                .transpose()
                .map(|o| o.expect("project_maps row missing after upsert"))
        }

        pub async fn delete_under(&self, user_id: Uuid, root_prefix: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM project_maps WHERE user_id = ? AND substr(project_root, 1, ?) = ?",
            )
            .bind(user_id.to_string())
            .bind(root_prefix.len() as i64)
            .bind(root_prefix)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }
}

pub(crate) mod postgres {
    use chrono::{Duration, Utc};
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewProjectMap, ProjectMapRow};

    use super::{SELECT_BY_ROOT_PG, row_to_pg};

    #[derive(Clone, Debug)]
    pub struct PgProjectMaps {
        pub pool: PgPool,
    }

    impl PgProjectMaps {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(
            &self,
            user_id: Uuid,
            project_root: &str,
        ) -> Result<Option<ProjectMapRow>, Error> {
            let row = sqlx::query(SELECT_BY_ROOT_PG)
                .bind(user_id.to_string())
                .bind(project_root)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_pg).transpose()
        }

        pub async fn put(&self, user_id: Uuid, req: NewProjectMap) -> Result<ProjectMapRow, Error> {
            let id = Uuid::new_v4().to_string();
            let now = Utc::now();
            let detected_at = now.to_rfc3339();
            let expires_at = (now + Duration::seconds(req.ttl_secs)).to_rfc3339();
            sqlx::query(
                "INSERT INTO project_maps (id, user_id, project_root, repo, ecosystem, map, manifests, detected_at, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (user_id, project_root) DO UPDATE SET \
                 repo = EXCLUDED.repo, ecosystem = EXCLUDED.ecosystem, map = EXCLUDED.map, \
                 manifests = EXCLUDED.manifests, detected_at = EXCLUDED.detected_at, expires_at = EXCLUDED.expires_at",
            )
            .bind(&id)
            .bind(user_id.to_string())
            .bind(&req.project_root)
            .bind(&req.repo)
            .bind(&req.ecosystem)
            .bind(&req.map)
            .bind(&req.manifests)
            .bind(&detected_at)
            .bind(&expires_at)
            .execute(&self.pool)
            .await?;
            let row = sqlx::query(SELECT_BY_ROOT_PG)
                .bind(user_id.to_string())
                .bind(&req.project_root)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref()
                .map(row_to_pg)
                .transpose()
                .map(|o| o.expect("project_maps row missing after upsert"))
        }

        pub async fn delete_under(&self, user_id: Uuid, root_prefix: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "DELETE FROM project_maps WHERE user_id = $1 AND substr(project_root, 1, $2) = $3",
            )
            .bind(user_id.to_string())
            .bind(root_prefix.len() as i64)
            .bind(root_prefix)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }
}
