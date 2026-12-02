//!
//! Per-user runtime overrides for the `internal` LLM provider
//! (multi-provider follow-up).
//!
//! The `internal` provider's boot config (`[llm]` / `LLM_*`) stays in
//! TOML/env; this table only carries the two knobs each user may edit
//! at runtime from Settings → LLM: `visible_models` (display filter)
//! and `enabled` (soft off switch). One row per user — a missing row
//! means "no override", i.e. the boot-config defaults apply.

use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

/// One row of `llm_internal_override` for a given user.
#[derive(Debug, Clone)]
pub struct LlmInternalOverride {
    pub visible_models: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub enum LlmInternalOverrideStore {
    Sqlite(sqlite::SqliteOverride),
    Postgres(postgres::PgOverride),
}

impl LlmInternalOverrideStore {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteOverride::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgOverride::new(p.clone())),
        }
    }

    /// Scope every per-row method to a single `user_id`.
    pub fn for_user(&self, user_id: Uuid) -> ScopedLlmInternalOverride {
        ScopedLlmInternalOverride {
            inner: self.clone(),
            user_id,
        }
    }

    /// Current override for `user_id`; `Ok(None)` when the user has
    /// no row yet (boot-config defaults apply).
    pub async fn get(&self, user_id: Uuid) -> Result<Option<LlmInternalOverride>, Error> {
        match self {
            Self::Sqlite(s) => s.get(user_id).await,
            Self::Postgres(p) => p.get(user_id).await,
        }
    }

    pub async fn upsert(
        &self,
        user_id: Uuid,
        visible_models: &str,
        enabled: bool,
    ) -> Result<LlmInternalOverride, Error> {
        match self {
            Self::Sqlite(s) => s.upsert(user_id, visible_models, enabled).await,
            Self::Postgres(p) => p.upsert(user_id, visible_models, enabled).await,
        }
    }
}

/// Per-user scoped view over [`LlmInternalOverrideStore`].
#[derive(Debug, Clone)]
pub struct ScopedLlmInternalOverride {
    inner: LlmInternalOverrideStore,
    user_id: Uuid,
}

impl ScopedLlmInternalOverride {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn get(&self) -> Result<Option<LlmInternalOverride>, Error> {
        self.inner.get(self.user_id).await
    }

    pub async fn upsert(
        &self,
        visible_models: &str,
        enabled: bool,
    ) -> Result<LlmInternalOverride, Error> {
        self.inner
            .upsert(self.user_id, visible_models, enabled)
            .await
    }
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;

    use super::LlmInternalOverride;

    #[derive(Clone, Debug)]
    pub struct SqliteOverride {
        pub pool: SqlitePool,
    }

    impl SqliteOverride {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<Option<LlmInternalOverride>, Error> {
            use sqlx::Row;
            let row = sqlx::query(
                "SELECT visible_models, enabled FROM llm_internal_override WHERE user_id = ?",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| {
                Ok(LlmInternalOverride {
                    visible_models: r.try_get("visible_models")?,
                    enabled: r.try_get::<i64, _>("enabled")? != 0,
                })
            })
            .transpose()
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            visible_models: &str,
            enabled: bool,
        ) -> Result<LlmInternalOverride, Error> {
            let enabled = if enabled { 1 } else { 0 };
            sqlx::query(
                "INSERT INTO llm_internal_override (user_id, visible_models, enabled, updated_at) \
                 VALUES (?, ?, ?, CURRENT_TIMESTAMP) \
                 ON CONFLICT (user_id) DO UPDATE SET visible_models = excluded.visible_models, \
                     enabled = excluded.enabled, updated_at = CURRENT_TIMESTAMP",
            )
            .bind(user_id.to_string())
            .bind(visible_models)
            .bind(enabled)
            .execute(&self.pool)
            .await?;
            self.get(user_id).await?.ok_or_else(|| {
                Error::Internal("llm_internal_override row missing after upsert".into())
            })
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;

    use super::LlmInternalOverride;

    #[derive(Clone, Debug)]
    pub struct PgOverride {
        pub pool: PgPool,
    }

    impl PgOverride {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<Option<LlmInternalOverride>, Error> {
            use sqlx::Row;
            let row = sqlx::query(
                "SELECT visible_models, enabled FROM llm_internal_override WHERE user_id = $1",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|r| {
                Ok(LlmInternalOverride {
                    visible_models: r.try_get("visible_models")?,
                    enabled: r.try_get::<i64, _>("enabled")? != 0,
                })
            })
            .transpose()
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            visible_models: &str,
            enabled: bool,
        ) -> Result<LlmInternalOverride, Error> {
            let enabled = if enabled { 1 } else { 0 };
            sqlx::query(
                "INSERT INTO llm_internal_override (user_id, visible_models, enabled, updated_at) \
                 VALUES ($1, $2, $3, NOW()) \
                 ON CONFLICT (user_id) DO UPDATE SET visible_models = EXCLUDED.visible_models, \
                     enabled = EXCLUDED.enabled, updated_at = NOW()",
            )
            .bind(user_id.to_string())
            .bind(visible_models)
            .bind(enabled)
            .execute(&self.pool)
            .await?;
            self.get(user_id).await?.ok_or_else(|| {
                Error::Internal("llm_internal_override row missing after upsert".into())
            })
        }
    }
}
