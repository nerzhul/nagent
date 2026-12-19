//! Per-user outbound webhook targets repository (X13).
//!
//! One row per delivery target: the outbound dispatcher fans events
//! (`run.finished`, …) out to the caller's ENABLED rows whose `events`
//! array matches. Same shape as [`crate::webhook_bindings`]:
//! engine-agnostic enum + scoped view, so the SQL `user_id` filter
//! cannot be accidentally dropped.
//!
//! `hmac_secret` stores the AES-256-GCM sealed secret (JSON
//! `{"nonce":"<hex>","ciphertext":"<hex>"}`) — never the plaintext
//! (AGENTS.md §6). The delivery path decrypts it in memory with the
//! vault key; no read path returns it.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewOutboundWebhook, OutboundWebhookRow};

pub(crate) fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .unwrap_or_else(|_| Utc::now())
}

fn conflict_if_unique_violation(err: sqlx::Error) -> Error {
    if let sqlx::Error::Database(db_err) = &err {
        let code = db_err.code().map(|c| c.to_string());
        let msg = db_err.message();
        if code.as_deref() == Some("23505")
            || code.as_deref() == Some("2067")
            || code.as_deref() == Some("1555")
            || msg.contains("UNIQUE constraint failed")
        {
            return Error::Conflict("a target with this name already exists".to_string());
        }
    }
    Error::Database(err)
}

const COLS: &str = "id, user_id, name, url, enabled, hmac_secret, events, created_at, updated_at";

fn row_to_target_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<OutboundWebhookRow, Error> {
    use sqlx::Row;
    Ok(OutboundWebhookRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: Uuid::parse_str(&row.try_get::<String, _>("user_id")?)?,
        name: row.try_get("name")?,
        url: row.try_get("url")?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        hmac_secret: row.try_get("hmac_secret")?,
        events: row.try_get("events")?,
        created_at: parse_ts(&row.try_get::<String, _>("created_at")?),
        updated_at: parse_ts(&row.try_get::<String, _>("updated_at")?),
    })
}

fn row_to_target_pg(row: &sqlx::postgres::PgRow) -> Result<OutboundWebhookRow, Error> {
    use sqlx::Row;
    Ok(OutboundWebhookRow {
        id: row.try_get::<Uuid, _>("id")?,
        user_id: row.try_get::<Uuid, _>("user_id")?,
        name: row.try_get("name")?,
        url: row.try_get("url")?,
        enabled: row.try_get::<bool, _>("enabled")?,
        hmac_secret: row.try_get("hmac_secret")?,
        events: row.try_get("events")?,
        created_at: row.try_get::<DateTime<Utc>, _>("created_at")?,
        updated_at: row.try_get::<DateTime<Utc>, _>("updated_at")?,
    })
}

#[derive(Debug, Clone)]
pub enum OutboundWebhooks {
    Sqlite(sqlite::SqliteOutboundWebhooks),
    Postgres(postgres::PgOutboundWebhooks),
}

impl OutboundWebhooks {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteOutboundWebhooks::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgOutboundWebhooks::new(p.clone())),
        }
    }

    pub fn for_user(&self, user_id: Uuid) -> ScopedOutboundWebhooks {
        ScopedOutboundWebhooks {
            inner: self.clone(),
            user_id,
        }
    }

    /// Every target of `user_id`, oldest first — the management routes.
    pub async fn list(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.list(user_id).await,
            OutboundWebhooks::Postgres(p) => p.list(user_id).await,
        }
    }

    /// The ENABLED targets of `user_id` — the dispatcher's fan-out set.
    pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.list_enabled(user_id).await,
            OutboundWebhooks::Postgres(p) => p.list_enabled(user_id).await,
        }
    }

    /// Target count (the route's per-user cap check).
    pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.count(user_id).await,
            OutboundWebhooks::Postgres(p) => p.count(user_id).await,
        }
    }

    pub async fn insert(
        &self,
        user_id: Uuid,
        req: NewOutboundWebhook,
    ) -> Result<OutboundWebhookRow, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.insert(user_id, req).await,
            OutboundWebhooks::Postgres(p) => p.insert(user_id, req).await,
        }
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.delete(user_id, id).await,
            OutboundWebhooks::Postgres(p) => p.delete(user_id, id).await,
        }
    }

    /// Toggle `enabled` without deleting the row. Returns the number
    /// of rows affected (0 = foreign or missing id → 404 at the route).
    pub async fn set_enabled(&self, user_id: Uuid, id: Uuid, enabled: bool) -> Result<u64, Error> {
        match self {
            OutboundWebhooks::Sqlite(s) => s.set_enabled(user_id, id, enabled).await,
            OutboundWebhooks::Postgres(p) => p.set_enabled(user_id, id, enabled).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScopedOutboundWebhooks {
    inner: OutboundWebhooks,
    user_id: Uuid,
}

impl ScopedOutboundWebhooks {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub async fn list(&self) -> Result<Vec<OutboundWebhookRow>, Error> {
        self.inner.list(self.user_id).await
    }

    pub async fn list_enabled(&self) -> Result<Vec<OutboundWebhookRow>, Error> {
        self.inner.list_enabled(self.user_id).await
    }

    pub async fn count(&self) -> Result<i64, Error> {
        self.inner.count(self.user_id).await
    }

    pub async fn insert(&self, req: NewOutboundWebhook) -> Result<OutboundWebhookRow, Error> {
        self.inner.insert(self.user_id, req).await
    }

    pub async fn delete(&self, id: Uuid) -> Result<u64, Error> {
        self.inner.delete(self.user_id, id).await
    }

    pub async fn set_enabled(&self, id: Uuid, enabled: bool) -> Result<u64, Error> {
        self.inner.set_enabled(self.user_id, id, enabled).await
    }
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewOutboundWebhook, OutboundWebhookRow};

    use super::{COLS, conflict_if_unique_violation, row_to_target_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteOutboundWebhooks {
        pub pool: SqlitePool,
    }

    impl SqliteOutboundWebhooks {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM outbound_webhooks WHERE user_id = ? ORDER BY created_at ASC, id ASC"
            );
            // sqlx 0.9 requires a `SqlSafeStr` query string; `COLS` is a
            // compile-time constant and every dynamic value is a bind
            // parameter, so opt out of the static-literal check.
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_target_sqlite).collect()
        }

        pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM outbound_webhooks WHERE user_id = ? AND enabled = 1 ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id.to_string())
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_target_sqlite).collect()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM outbound_webhooks WHERE user_id = ?")
                .bind(user_id.to_string())
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn insert(
            &self,
            user_id: Uuid,
            req: NewOutboundWebhook,
        ) -> Result<OutboundWebhookRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO outbound_webhooks (id, user_id, name, url, enabled, hmac_secret, events) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(user_id.to_string())
            .bind(&req.name)
            .bind(&req.url)
            .bind(if req.enabled { 1i64 } else { 0i64 })
            .bind(&req.hmac_secret)
            .bind(&req.events)
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            debug_assert!(res.rows_affected() == 1);
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("outbound_webhooks row missing after insert".into()))
        }

        async fn get_by_id(&self, id: Uuid) -> Result<Option<OutboundWebhookRow>, Error> {
            let sql = format!("SELECT {COLS} FROM outbound_webhooks WHERE id = ?");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_target_sqlite).transpose()
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM outbound_webhooks WHERE user_id = ? AND id = ?")
                .bind(user_id.to_string())
                .bind(id.to_string())
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_enabled(
            &self,
            user_id: Uuid,
            id: Uuid,
            enabled: bool,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE outbound_webhooks SET enabled = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE user_id = ? AND id = ?",
            )
            .bind(if enabled { 1i64 } else { 0i64 })
            .bind(user_id.to_string())
            .bind(id.to_string())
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
    use crate::types::{NewOutboundWebhook, OutboundWebhookRow};

    use super::{COLS, conflict_if_unique_violation, row_to_target_pg};

    #[derive(Clone, Debug)]
    pub struct PgOutboundWebhooks {
        pub pool: PgPool,
    }

    impl PgOutboundWebhooks {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn list(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM outbound_webhooks WHERE user_id = $1 ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_target_pg).collect()
        }

        pub async fn list_enabled(&self, user_id: Uuid) -> Result<Vec<OutboundWebhookRow>, Error> {
            let sql = format!(
                "SELECT {COLS} FROM outbound_webhooks WHERE user_id = $1 AND enabled ORDER BY created_at ASC, id ASC"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_target_pg).collect()
        }

        pub async fn count(&self, user_id: Uuid) -> Result<i64, Error> {
            use sqlx::Row;
            let row = sqlx::query("SELECT COUNT(*) AS n FROM outbound_webhooks WHERE user_id = $1")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?;
            Ok(row.try_get::<i64, _>("n")?)
        }

        pub async fn insert(
            &self,
            user_id: Uuid,
            req: NewOutboundWebhook,
        ) -> Result<OutboundWebhookRow, Error> {
            let id = Uuid::new_v4();
            let res = sqlx::query(
                "INSERT INTO outbound_webhooks (id, user_id, name, url, enabled, hmac_secret, events) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(user_id)
            .bind(&req.name)
            .bind(&req.url)
            .bind(req.enabled)
            .bind(&req.hmac_secret)
            .bind(&req.events)
            .execute(&self.pool)
            .await
            .map_err(conflict_if_unique_violation)?;
            debug_assert!(res.rows_affected() == 1);
            self.get_by_id(id)
                .await?
                .ok_or_else(|| Error::Internal("outbound_webhooks row missing after insert".into()))
        }

        async fn get_by_id(&self, id: Uuid) -> Result<Option<OutboundWebhookRow>, Error> {
            let sql = format!("SELECT {COLS} FROM outbound_webhooks WHERE id = $1");
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_target_pg).transpose()
        }

        pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query("DELETE FROM outbound_webhooks WHERE user_id = $1 AND id = $2")
                .bind(user_id)
                .bind(id)
                .execute(&self.pool)
                .await?;
            Ok(res.rows_affected())
        }

        pub async fn set_enabled(
            &self,
            user_id: Uuid,
            id: Uuid,
            enabled: bool,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE outbound_webhooks SET enabled = $1, updated_at = NOW() \
                 WHERE user_id = $2 AND id = $3",
            )
            .bind(enabled)
            .bind(user_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }
    }
}
