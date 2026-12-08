//! Inbound webhook delivery log (plan 1796658886857 Axis 3 §3.4
//! item 1, migration 0024).
//!
//! `POST /api/webhooks/:source` is enqueue-only in v1: the handler
//! verifies the provider signature, dedupes on `(source, delivery_id)`
//! via [`WebhookEvents::insert_if_absent`], maps the payload's repo to
//! the owning user and persists one row with `status = 'pending'` —
//! the row IS the queue. A later worker drains pending rows into
//! headless runs (`blueprint_runs.source = 'webhook'`, migration
//! 0023).
//!
//! Rows never carry the raw payload, the signature, or any secret
//! (AGENTS.md §6): only `payload_sha256`, the event name, the repo
//! full name and the resolved `user_id`.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{NewWebhookEvent, WebhookEventRow};

pub(crate) fn parse_ts_opt(s: Option<String>) -> Option<DateTime<Utc>> {
    s.map(|s| {
        DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Utc))
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
            })
            .unwrap_or_else(|_| Utc::now())
    })
}

fn row_to_webhook_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<WebhookEventRow, Error> {
    use sqlx::Row;
    Ok(WebhookEventRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        source: row.try_get("source")?,
        delivery_id: row.try_get("delivery_id")?,
        event: row.try_get("event")?,
        repo: row.try_get("repo")?,
        payload_sha256: row.try_get("payload_sha256")?,
        user_id: row
            .try_get::<Option<String>, _>("user_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        status: row.try_get("status")?,
        received_at: parse_ts_opt(row.try_get::<Option<String>, _>("received_at")?)
            .unwrap_or_else(Utc::now),
        processed_at: parse_ts_opt(row.try_get::<Option<String>, _>("processed_at")?),
        error: row.try_get("error")?,
    })
}

fn row_to_webhook_pg(row: &sqlx::postgres::PgRow) -> Result<WebhookEventRow, Error> {
    use sqlx::Row;
    Ok(WebhookEventRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        source: row.try_get("source")?,
        delivery_id: row.try_get("delivery_id")?,
        event: row.try_get("event")?,
        repo: row.try_get("repo")?,
        payload_sha256: row.try_get("payload_sha256")?,
        user_id: row
            .try_get::<Option<String>, _>("user_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        status: row.try_get("status")?,
        received_at: parse_ts_opt(row.try_get::<Option<String>, _>("received_at")?)
            .unwrap_or_else(Utc::now),
        processed_at: parse_ts_opt(row.try_get::<Option<String>, _>("processed_at")?),
        error: row.try_get("error")?,
    })
}

#[derive(Debug, Clone)]
pub enum WebhookEvents {
    Sqlite(sqlite::SqliteWebhookEvents),
    Postgres(postgres::PgWebhookEvents),
}

impl WebhookEvents {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteWebhookEvents::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgWebhookEvents::new(p.clone())),
        }
    }

    /// Insert the delivery row unless `(source, delivery_id)` already
    /// exists. Returns `Ok(true)` when the row was inserted and
    /// `Ok(false)` when it is a replayed delivery (dedupe).
    pub async fn insert_if_absent(&self, ev: NewWebhookEvent) -> Result<bool, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.insert_if_absent(ev).await,
            WebhookEvents::Postgres(p) => p.insert_if_absent(ev).await,
        }
    }

    /// Attach the parsed event name, repo full name and resolved owner
    /// to an existing delivery row.
    pub async fn attach(
        &self,
        source: &str,
        delivery_id: &str,
        event: Option<&str>,
        repo: Option<&str>,
        user_id: Uuid,
    ) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.attach(source, delivery_id, event, repo, user_id).await,
            WebhookEvents::Postgres(p) => p.attach(source, delivery_id, event, repo, user_id).await,
        }
    }

    /// Fetch one delivery row (tests + future worker).
    pub async fn get(
        &self,
        source: &str,
        delivery_id: &str,
    ) -> Result<Option<WebhookEventRow>, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.get(source, delivery_id).await,
            WebhookEvents::Postgres(p) => p.get(source, delivery_id).await,
        }
    }

    /// Pending deliveries, oldest first — the drain cursor of the
    /// future webhook worker (admin context, like the scheduler's
    /// `Schedules::due`).
    pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.pending(limit).await,
            WebhookEvents::Postgres(p) => p.pending(limit).await,
        }
    }
}

pub(crate) mod sqlite {
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewWebhookEvent, WebhookEventRow};

    use super::row_to_webhook_sqlite;

    #[derive(Clone, Debug)]
    pub struct SqliteWebhookEvents {
        pub pool: SqlitePool,
    }

    impl SqliteWebhookEvents {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub async fn insert_if_absent(&self, ev: NewWebhookEvent) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT OR IGNORE INTO webhook_events (id, source, delivery_id, payload_sha256) VALUES (?, ?, ?, ?)",
            )
            .bind(ev.id.to_string())
            .bind(&ev.source)
            .bind(&ev.delivery_id)
            .bind(&ev.payload_sha256)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn attach(
            &self,
            source: &str,
            delivery_id: &str,
            event: Option<&str>,
            repo: Option<&str>,
            user_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET event = ?, repo = ?, user_id = ? WHERE source = ? AND delivery_id = ?",
            )
            .bind(event)
            .bind(repo)
            .bind(user_id.to_string())
            .bind(source)
            .bind(delivery_id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn get(
            &self,
            source: &str,
            delivery_id: &str,
        ) -> Result<Option<WebhookEventRow>, Error> {
            let row = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error FROM webhook_events WHERE source = ? AND delivery_id = ?",
            )
            .bind(source)
            .bind(delivery_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_sqlite).transpose()
        }

        pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error FROM webhook_events WHERE status = 'pending' ORDER BY received_at ASC, id ASC LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_sqlite).collect()
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{NewWebhookEvent, WebhookEventRow};

    use super::row_to_webhook_pg;

    #[derive(Clone, Debug)]
    pub struct PgWebhookEvents {
        pub pool: PgPool,
    }

    impl PgWebhookEvents {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub async fn insert_if_absent(&self, ev: NewWebhookEvent) -> Result<bool, Error> {
            let res = sqlx::query(
                "INSERT INTO webhook_events (id, source, delivery_id, payload_sha256) VALUES ($1, $2, $3, $4) ON CONFLICT (source, delivery_id) DO NOTHING",
            )
            .bind(ev.id.to_string())
            .bind(&ev.source)
            .bind(&ev.delivery_id)
            .bind(&ev.payload_sha256)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn attach(
            &self,
            source: &str,
            delivery_id: &str,
            event: Option<&str>,
            repo: Option<&str>,
            user_id: Uuid,
        ) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET event = $1, repo = $2, user_id = $3 WHERE source = $4 AND delivery_id = $5",
            )
            .bind(event)
            .bind(repo)
            .bind(user_id.to_string())
            .bind(source)
            .bind(delivery_id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn get(
            &self,
            source: &str,
            delivery_id: &str,
        ) -> Result<Option<WebhookEventRow>, Error> {
            let row = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error FROM webhook_events WHERE source = $1 AND delivery_id = $2",
            )
            .bind(source)
            .bind(delivery_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_pg).transpose()
        }

        pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error FROM webhook_events WHERE status = 'pending' ORDER BY received_at ASC, id ASC LIMIT $1",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_pg).collect()
        }
    }
}
