use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{UserPreferences, UserPreferencesUpdate};

#[derive(Debug, Clone)]
pub enum Preferences {
    Sqlite(sqlite::SqlitePreferences),
    Postgres(postgres::PgPreferences),
}

impl Preferences {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqlitePreferences::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgPreferences::new(p.clone())),
        }
    }

    /// Scope every per-user method to a single `user_id`. The
    /// returned [`ScopedPreferences`] drops the `user_id` argument
    /// on its per-row methods so a route handler holding a scoped
    /// view cannot accidentally target another user's row (plan
    /// 4.A, plan S4).
    pub fn for_user(&self, user_id: Uuid) -> ScopedPreferences {
        ScopedPreferences {
            inner: self.clone(),
            user_id,
        }
    }

    pub async fn get(&self, user_id: Uuid) -> Result<UserPreferences, Error> {
        match self {
            Preferences::Sqlite(s) => s.get(user_id).await,
            Preferences::Postgres(s) => s.get(user_id).await,
        }
    }

    pub async fn upsert(
        &self,
        user_id: Uuid,
        update: &UserPreferencesUpdate,
    ) -> Result<UserPreferences, Error> {
        match self {
            Preferences::Sqlite(s) => s.upsert(user_id, update).await,
            Preferences::Postgres(s) => s.upsert(user_id, update).await,
        }
    }
}

/// Per-user scoped view over [`Preferences`].
///
/// The scoped methods (`get`, `upsert`) do NOT take a `user_id`
/// argument; the filter is fixed at construction (per-user isolation
/// enforced by construction).
#[derive(Debug, Clone)]
pub struct ScopedPreferences {
    inner: Preferences,
    user_id: Uuid,
}

impl ScopedPreferences {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn get(&self) -> Result<UserPreferences, Error> {
        self.inner.get(self.user_id).await
    }

    /// Replace the preferences row for the scoped user.
    ///
    /// Takes the whole [`UserPreferencesUpdate`] — partial PUTs are
    /// rejected at the HTTP boundary so we can treat this as a
    /// strict atomic replace (matches the "all fields required"
    /// contract documented in `auth::routes::PutPreferencesBody`).
    /// Pass `None` for `reply_language` to clear the preference
    /// ("Auto" mode — fall back to the user's input language); same
    /// for `additional_instructions` (no user-supplied suffix) and
    /// `temperature` (fall back to the upstream model default).
    pub async fn upsert(&self, update: UserPreferencesUpdate) -> Result<UserPreferences, Error> {
        self.inner.upsert(self.user_id, &update).await
    }
}

pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{UserPreferences, UserPreferencesUpdate};

    #[derive(Clone, Debug)]
    pub struct SqlitePreferences {
        pub pool: SqlitePool,
    }

    impl SqlitePreferences {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<UserPreferences, Error> {
            let row = sqlx::query(
                "SELECT share_location_enabled, share_timezone_enabled, reply_language, \
                        additional_instructions, temperature, memory_enabled, \
                        sandbox_write, sandbox_exec, subtask_model, updated_at \
                 FROM user_preferences WHERE user_id = ?",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else {
                return Ok(UserPreferences {
                    share_location_enabled: false,
                    share_timezone_enabled: false,
                    reply_language: None,
                    additional_instructions: None,
                    temperature: None,
                    memory_enabled: false,
                    sandbox_write: None,
                    sandbox_exec: None,
                    subtask_model: None,
                    updated_at: Utc::now(),
                });
            };
            Ok(UserPreferences {
                share_location_enabled: row_to_bool(&r, "share_location_enabled")?,
                share_timezone_enabled: row_to_bool(&r, "share_timezone_enabled")?,
                reply_language: r.try_get::<Option<String>, _>("reply_language")?,
                additional_instructions: r
                    .try_get::<Option<String>, _>("additional_instructions")?,
                temperature: r.try_get::<Option<f32>, _>("temperature")?,
                memory_enabled: row_to_bool(&r, "memory_enabled")?,
                sandbox_write: opt_row_to_bool(&r, "sandbox_write")?,
                sandbox_exec: opt_row_to_bool(&r, "sandbox_exec")?,
                subtask_model: r.try_get::<Option<String>, _>("subtask_model")?,
                updated_at: parse_rfc3339(&r.try_get::<String, _>("updated_at")?),
            })
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            update: &UserPreferencesUpdate,
        ) -> Result<UserPreferences, Error> {
            let user_id_str = user_id.to_string();
            sqlx::query(
                "INSERT INTO user_preferences \
                    (user_id, share_location_enabled, share_timezone_enabled, \
                     reply_language, additional_instructions, temperature, \
                     memory_enabled, sandbox_write, sandbox_exec, subtask_model, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP) \
                 ON CONFLICT(user_id) DO UPDATE SET \
                     share_location_enabled = excluded.share_location_enabled, \
                     share_timezone_enabled = excluded.share_timezone_enabled, \
                     reply_language = excluded.reply_language, \
                     additional_instructions = excluded.additional_instructions, \
                     temperature = excluded.temperature, \
                     memory_enabled = excluded.memory_enabled, \
                     sandbox_write = excluded.sandbox_write, \
                     sandbox_exec = excluded.sandbox_exec, \
                     subtask_model = excluded.subtask_model, \
                     updated_at = CURRENT_TIMESTAMP",
            )
            .bind(&user_id_str)
            .bind(if update.share_location_enabled {
                1_i64
            } else {
                0_i64
            })
            .bind(if update.share_timezone_enabled {
                1_i64
            } else {
                0_i64
            })
            .bind(update.reply_language.clone())
            .bind(update.additional_instructions.clone())
            .bind(update.temperature)
            .bind(if update.memory_enabled { 1_i64 } else { 0_i64 })
            .bind(update.sandbox_write.map(|b| if b { 1_i64 } else { 0_i64 }))
            .bind(update.sandbox_exec.map(|b| if b { 1_i64 } else { 0_i64 }))
            .bind(update.subtask_model.clone())
            .execute(&self.pool)
            .await?;
            self.get(user_id).await
        }
    }

    fn row_to_bool(row: &sqlx::sqlite::SqliteRow, col: &str) -> Result<bool, Error> {
        let n: i64 = row.try_get(col)?;
        Ok(n != 0)
    }

    /// NULL-able boolean column → `Option<bool>` (sqlite stores
    /// booleans as 0/1 integers).
    fn opt_row_to_bool(row: &sqlx::sqlite::SqliteRow, col: &str) -> Result<Option<bool>, Error> {
        Ok(row.try_get::<Option<i64>, _>(col)?.map(|n| n != 0))
    }

    fn parse_rfc3339(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    }
}

pub(crate) mod postgres {
    use chrono::{DateTime, Utc};
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{UserPreferences, UserPreferencesUpdate};

    #[derive(Clone, Debug)]
    pub struct PgPreferences {
        pub pool: PgPool,
    }

    impl PgPreferences {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<UserPreferences, Error> {
            let row = sqlx::query(
                "SELECT share_location_enabled, share_timezone_enabled, reply_language, \
                        additional_instructions, temperature, memory_enabled, \
                        sandbox_write, sandbox_exec, subtask_model, updated_at \
                 FROM user_preferences WHERE user_id = $1",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else {
                return Ok(UserPreferences {
                    share_location_enabled: false,
                    share_timezone_enabled: false,
                    reply_language: None,
                    additional_instructions: None,
                    temperature: None,
                    memory_enabled: false,
                    sandbox_write: None,
                    sandbox_exec: None,
                    subtask_model: None,
                    updated_at: Utc::now(),
                });
            };
            Ok(UserPreferences {
                share_location_enabled: row_to_bool(&r, "share_location_enabled")?,
                share_timezone_enabled: row_to_bool(&r, "share_timezone_enabled")?,
                reply_language: r.try_get::<Option<String>, _>("reply_language")?,
                additional_instructions: r
                    .try_get::<Option<String>, _>("additional_instructions")?,
                temperature: r.try_get::<Option<f32>, _>("temperature")?,
                memory_enabled: row_to_bool(&r, "memory_enabled")?,
                sandbox_write: opt_row_to_bool(&r, "sandbox_write")?,
                sandbox_exec: opt_row_to_bool(&r, "sandbox_exec")?,
                subtask_model: r.try_get::<Option<String>, _>("subtask_model")?,
                updated_at: parse_rfc3339(&r.try_get::<String, _>("updated_at")?),
            })
        }

        pub async fn upsert(
            &self,
            user_id: Uuid,
            update: &UserPreferencesUpdate,
        ) -> Result<UserPreferences, Error> {
            sqlx::query(
                "INSERT INTO user_preferences \
                    (user_id, share_location_enabled, share_timezone_enabled, \
                     reply_language, additional_instructions, temperature, \
                     memory_enabled, sandbox_write, sandbox_exec, subtask_model, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
                 ON CONFLICT (user_id) DO UPDATE SET \
                     share_location_enabled = EXCLUDED.share_location_enabled, \
                     share_timezone_enabled = EXCLUDED.share_timezone_enabled, \
                     reply_language = EXCLUDED.reply_language, \
                     additional_instructions = EXCLUDED.additional_instructions, \
                     temperature = EXCLUDED.temperature, \
                     memory_enabled = EXCLUDED.memory_enabled, \
                     sandbox_write = EXCLUDED.sandbox_write, \
                     sandbox_exec = EXCLUDED.sandbox_exec, \
                     subtask_model = EXCLUDED.subtask_model, \
                     updated_at = EXCLUDED.updated_at",
            )
            .bind(user_id.to_string())
            .bind(if update.share_location_enabled {
                1i64
            } else {
                0i64
            })
            .bind(if update.share_timezone_enabled {
                1i64
            } else {
                0i64
            })
            .bind(update.reply_language.clone())
            .bind(update.additional_instructions.clone())
            .bind(update.temperature)
            .bind(if update.memory_enabled { 1i64 } else { 0i64 })
            .bind(update.sandbox_write.map(|b| if b { 1i64 } else { 0i64 }))
            .bind(update.sandbox_exec.map(|b| if b { 1i64 } else { 0i64 }))
            .bind(update.subtask_model.clone())
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
            self.get(user_id).await
        }
    }

    fn row_to_bool(row: &sqlx::postgres::PgRow, col: &str) -> Result<bool, Error> {
        let n: i32 = row.try_get(col)?;
        Ok(n != 0)
    }

    fn opt_row_to_bool(row: &sqlx::postgres::PgRow, col: &str) -> Result<Option<bool>, Error> {
        Ok(row.try_get::<Option<i32>, _>(col)?.map(|n| n != 0))
    }

    fn parse_rfc3339(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    }
}
