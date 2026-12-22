//! Persistence for opt-in TOTP enrollment and single-use recovery codes.
//!
//! The repository handles ciphertext and code hashes only. Encryption,
//! plaintext generation, and HTTP concerns stay in `nagent-server`.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;

#[derive(Debug, Clone)]
pub struct TotpRecord {
    pub user_id: Uuid,
    pub secret_nonce: Vec<u8>,
    pub secret_ciphertext: Vec<u8>,
    pub enabled: bool,
    pub last_counter: Option<u64>,
    pub confirmed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewTotpEnrollment {
    pub user_id: Uuid,
    pub secret_nonce: Vec<u8>,
    pub secret_ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterAdvance {
    Advanced,
    Replayed,
    NotEnabled,
}

#[derive(Debug, Clone)]
pub enum Totp {
    #[cfg(feature = "db-sqlite")]
    Sqlite(sqlite::SqliteTotp),
    #[cfg(feature = "db-postgres")]
    Postgres(postgres::PgTotp),
}

impl Totp {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            #[cfg(feature = "db-sqlite")]
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteTotp::new(p.clone())),
            #[cfg(feature = "db-postgres")]
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgTotp::new(p.clone())),
            #[allow(unreachable_patterns)]
            _ => panic!("no database driver compiled in"),
        }
    }

    pub async fn get(&self, user_id: Uuid) -> Result<Option<TotpRecord>, Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => s.get(user_id).await,
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => s.get(user_id).await,
        }
    }

    pub async fn start_enrollment(&self, enrollment: NewTotpEnrollment) -> Result<(), Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => s.start_enrollment(enrollment).await,
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => s.start_enrollment(enrollment).await,
        }
    }

    pub async fn activate(
        &self,
        user_id: Uuid,
        counter: u64,
        recovery_code_hashes: Vec<[u8; 32]>,
    ) -> Result<bool, Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => s.activate(user_id, counter, recovery_code_hashes).await,
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => s.activate(user_id, counter, recovery_code_hashes).await,
        }
    }

    pub async fn advance_counter(
        &self,
        user_id: Uuid,
        previous_counter: Option<u64>,
        new_counter: u64,
    ) -> Result<CounterAdvance, Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => {
                s.advance_counter(user_id, previous_counter, new_counter)
                    .await
            }
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => {
                s.advance_counter(user_id, previous_counter, new_counter)
                    .await
            }
        }
    }

    pub async fn consume_recovery_code(
        &self,
        user_id: Uuid,
        code_hash: &[u8; 32],
    ) -> Result<bool, Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => s.consume_recovery_code(user_id, code_hash).await,
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => s.consume_recovery_code(user_id, code_hash).await,
        }
    }

    pub async fn disable(&self, user_id: Uuid) -> Result<bool, Error> {
        match self {
            #[cfg(feature = "db-sqlite")]
            Self::Sqlite(s) => s.disable(user_id).await,
            #[cfg(feature = "db-postgres")]
            Self::Postgres(s) => s.disable(user_id).await,
        }
    }
}

#[cfg(feature = "db-sqlite")]
pub(crate) mod sqlite {
    use chrono::{DateTime, Utc};
    use sqlx::{Row, SqlitePool};
    use uuid::Uuid;

    use super::{CounterAdvance, NewTotpEnrollment, TotpRecord};
    use crate::error::Error;

    #[derive(Clone, Debug)]
    pub struct SqliteTotp {
        pool: SqlitePool,
    }

    impl SqliteTotp {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<Option<TotpRecord>, Error> {
            let row = sqlx::query(
                "SELECT user_id, secret_nonce, secret_ciphertext, enabled, last_counter, confirmed_at \
                 FROM user_totp WHERE user_id = ?",
            )
            .bind(user_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.map(|row| record_from_sqlite(&row)).transpose()
        }

        pub async fn start_enrollment(&self, enrollment: NewTotpEnrollment) -> Result<(), Error> {
            let now = Utc::now().to_rfc3339();
            let result = sqlx::query(
                "INSERT INTO user_totp \
                 (user_id, secret_nonce, secret_ciphertext, enabled, last_counter, created_at, updated_at, confirmed_at) \
                 VALUES (?, ?, ?, 0, NULL, ?, ?, NULL) \
                 ON CONFLICT(user_id) DO UPDATE SET \
                 secret_nonce = excluded.secret_nonce, \
                 secret_ciphertext = excluded.secret_ciphertext, \
                 enabled = 0, last_counter = NULL, updated_at = excluded.updated_at, confirmed_at = NULL \
                 WHERE user_totp.enabled = 0",
            )
            .bind(enrollment.user_id.to_string())
            .bind(enrollment.secret_nonce)
            .bind(enrollment.secret_ciphertext)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await?;
            if result.rows_affected() == 0 {
                return Err(Error::Conflict("TOTP is already enabled".into()));
            }
            Ok(())
        }

        pub async fn activate(
            &self,
            user_id: Uuid,
            counter: u64,
            recovery_code_hashes: Vec<[u8; 32]>,
        ) -> Result<bool, Error> {
            let mut tx = self.pool.begin().await?;
            let now = Utc::now().to_rfc3339();
            let result = sqlx::query(
                "UPDATE user_totp SET enabled = 1, last_counter = ?, confirmed_at = ?, updated_at = ? \
                 WHERE user_id = ? AND enabled = 0",
            )
            .bind(counter as i64)
            .bind(&now)
            .bind(&now)
            .bind(user_id.to_string())
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() != 1 {
                tx.rollback().await?;
                return Ok(false);
            }
            sqlx::query("DELETE FROM totp_recovery_codes WHERE user_id = ?")
                .bind(user_id.to_string())
                .execute(&mut *tx)
                .await?;
            for code_hash in recovery_code_hashes {
                sqlx::query(
                    "INSERT INTO totp_recovery_codes (id, user_id, code_hash, created_at) VALUES (?, ?, ?, ?)",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(user_id.to_string())
                .bind(&code_hash[..])
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(true)
        }

        pub async fn advance_counter(
            &self,
            user_id: Uuid,
            previous_counter: Option<u64>,
            new_counter: u64,
        ) -> Result<CounterAdvance, Error> {
            let result = match previous_counter {
                Some(previous) => {
                    sqlx::query(
                        "UPDATE user_totp SET last_counter = ?, updated_at = ? \
                         WHERE user_id = ? AND enabled = 1 AND last_counter = ? AND last_counter < ?",
                    )
                    .bind(new_counter as i64)
                    .bind(Utc::now().to_rfc3339())
                    .bind(user_id.to_string())
                    .bind(previous as i64)
                    .bind(new_counter as i64)
                    .execute(&self.pool)
                    .await?
                }
                None => {
                    sqlx::query(
                        "UPDATE user_totp SET last_counter = ?, updated_at = ? \
                         WHERE user_id = ? AND enabled = 1 AND last_counter IS NULL",
                    )
                    .bind(new_counter as i64)
                    .bind(Utc::now().to_rfc3339())
                    .bind(user_id.to_string())
                    .execute(&self.pool)
                    .await?
                }
            };
            if result.rows_affected() == 1 {
                return Ok(CounterAdvance::Advanced);
            }
            let enabled = sqlx::query("SELECT enabled FROM user_totp WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            match enabled {
                Some(row) if row.try_get::<i64, _>("enabled")? != 0 => Ok(CounterAdvance::Replayed),
                _ => Ok(CounterAdvance::NotEnabled),
            }
        }

        pub async fn consume_recovery_code(
            &self,
            user_id: Uuid,
            code_hash: &[u8; 32],
        ) -> Result<bool, Error> {
            let result = sqlx::query(
                "UPDATE totp_recovery_codes SET used_at = ? \
                 WHERE user_id = ? AND code_hash = ? AND used_at IS NULL",
            )
            .bind(Utc::now().to_rfc3339())
            .bind(user_id.to_string())
            .bind(&code_hash[..])
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() == 1)
        }

        pub async fn disable(&self, user_id: Uuid) -> Result<bool, Error> {
            let mut tx = self.pool.begin().await?;
            let result = sqlx::query("DELETE FROM user_totp WHERE user_id = ?")
                .bind(user_id.to_string())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM totp_recovery_codes WHERE user_id = ?")
                .bind(user_id.to_string())
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(result.rows_affected() == 1)
        }
    }

    fn record_from_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<TotpRecord, Error> {
        let confirmed_at: Option<String> = row.try_get("confirmed_at")?;
        Ok(TotpRecord {
            user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
            secret_nonce: row.try_get("secret_nonce")?,
            secret_ciphertext: row.try_get("secret_ciphertext")?,
            enabled: row.try_get::<i64, _>("enabled")? != 0,
            last_counter: row
                .try_get::<Option<i64>, _>("last_counter")?
                .map(|value| value as u64),
            confirmed_at: confirmed_at.map(|value| parse_timestamp(&value)),
        })
    }

    fn parse_timestamp(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .map(|value| value.with_timezone(&Utc))
            .unwrap_or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
                    .map(|value| value.and_utc())
                    .unwrap_or_else(|_| Utc::now())
            })
    }
}

#[cfg(feature = "db-postgres")]
pub(crate) mod postgres {
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use super::{CounterAdvance, NewTotpEnrollment, TotpRecord};
    use crate::error::Error;

    #[derive(Clone, Debug)]
    pub struct PgTotp {
        pool: PgPool,
    }

    impl PgTotp {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn get(&self, user_id: Uuid) -> Result<Option<TotpRecord>, Error> {
            let row = sqlx::query(
                "SELECT user_id, secret_nonce, secret_ciphertext, enabled, last_counter, confirmed_at \
                 FROM user_totp WHERE user_id = $1",
            )
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
            row.map(|row| {
                Ok(TotpRecord {
                    user_id: row.try_get("user_id")?,
                    secret_nonce: row.try_get("secret_nonce")?,
                    secret_ciphertext: row.try_get("secret_ciphertext")?,
                    enabled: row.try_get("enabled")?,
                    last_counter: row
                        .try_get::<Option<i64>, _>("last_counter")?
                        .map(|value| value as u64),
                    confirmed_at: row.try_get("confirmed_at")?,
                })
            })
            .transpose()
        }

        pub async fn start_enrollment(&self, enrollment: NewTotpEnrollment) -> Result<(), Error> {
            let result = sqlx::query(
                "INSERT INTO user_totp \
                 (user_id, secret_nonce, secret_ciphertext, enabled, last_counter, created_at, updated_at, confirmed_at) \
                 VALUES ($1, $2, $3, FALSE, NULL, NOW(), NOW(), NULL) \
                 ON CONFLICT(user_id) DO UPDATE SET \
                 secret_nonce = EXCLUDED.secret_nonce, \
                 secret_ciphertext = EXCLUDED.secret_ciphertext, \
                 enabled = FALSE, last_counter = NULL, updated_at = NOW(), confirmed_at = NULL \
                 WHERE user_totp.enabled = FALSE",
            )
            .bind(enrollment.user_id)
            .bind(enrollment.secret_nonce)
            .bind(enrollment.secret_ciphertext)
            .execute(&self.pool)
            .await?;
            if result.rows_affected() == 0 {
                return Err(Error::Conflict("TOTP is already enabled".into()));
            }
            Ok(())
        }

        pub async fn activate(
            &self,
            user_id: Uuid,
            counter: u64,
            recovery_code_hashes: Vec<[u8; 32]>,
        ) -> Result<bool, Error> {
            let mut tx = self.pool.begin().await?;
            let result = sqlx::query(
                "UPDATE user_totp SET enabled = TRUE, last_counter = $1, confirmed_at = NOW(), updated_at = NOW() \
                 WHERE user_id = $2 AND enabled = FALSE",
            )
            .bind(counter as i64)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() != 1 {
                tx.rollback().await?;
                return Ok(false);
            }
            sqlx::query("DELETE FROM totp_recovery_codes WHERE user_id = $1")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            for code_hash in recovery_code_hashes {
                sqlx::query(
                    "INSERT INTO totp_recovery_codes (id, user_id, code_hash, created_at) VALUES ($1, $2, $3, NOW())",
                )
                .bind(Uuid::new_v4())
                .bind(user_id)
                .bind(&code_hash[..])
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(true)
        }

        pub async fn advance_counter(
            &self,
            user_id: Uuid,
            previous_counter: Option<u64>,
            new_counter: u64,
        ) -> Result<CounterAdvance, Error> {
            let result = match previous_counter {
                Some(previous) => {
                    sqlx::query(
                        "UPDATE user_totp SET last_counter = $1, updated_at = NOW() \
                         WHERE user_id = $2 AND enabled = TRUE AND last_counter = $3 AND last_counter < $1",
                    )
                    .bind(new_counter as i64)
                    .bind(user_id)
                    .bind(previous as i64)
                    .execute(&self.pool)
                    .await?
                }
                None => {
                    sqlx::query(
                        "UPDATE user_totp SET last_counter = $1, updated_at = NOW() \
                         WHERE user_id = $2 AND enabled = TRUE AND last_counter IS NULL",
                    )
                    .bind(new_counter as i64)
                    .bind(user_id)
                    .execute(&self.pool)
                    .await?
                }
            };
            if result.rows_affected() == 1 {
                return Ok(CounterAdvance::Advanced);
            }
            let enabled = sqlx::query("SELECT enabled FROM user_totp WHERE user_id = $1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
            match enabled {
                Some(row) if row.try_get::<bool, _>("enabled")? => Ok(CounterAdvance::Replayed),
                _ => Ok(CounterAdvance::NotEnabled),
            }
        }

        pub async fn consume_recovery_code(
            &self,
            user_id: Uuid,
            code_hash: &[u8; 32],
        ) -> Result<bool, Error> {
            let result = sqlx::query(
                "UPDATE totp_recovery_codes SET used_at = NOW() \
                 WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL",
            )
            .bind(user_id)
            .bind(&code_hash[..])
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() == 1)
        }

        pub async fn disable(&self, user_id: Uuid) -> Result<bool, Error> {
            let mut tx = self.pool.begin().await?;
            let result = sqlx::query("DELETE FROM user_totp WHERE user_id = $1")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM totp_recovery_codes WHERE user_id = $1")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(result.rows_affected() == 1)
        }
    }
}
