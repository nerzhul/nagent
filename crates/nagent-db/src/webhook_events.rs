//! Inbound webhook delivery log.
//!
//! `POST /api/webhooks/{source}` is enqueue-only in v1: the handler
//! verifies the provider signature, dedupes on `(source, delivery_id)`
//! via [`WebhookEvents::insert_if_absent`], maps the payload's repo to
//! the owning user and persists one row with `status = 'pending'` —
//! the row IS the queue. A later worker drains pending rows into
//! headless runs (`blueprint_runs.source = 'webhook'`).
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
        event_summary: row.try_get("event_summary")?,
        run_id: row
            .try_get::<Option<String>, _>("run_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
    })
}

fn row_to_webhook_pg(row: &sqlx::postgres::PgRow) -> Result<WebhookEventRow, Error> {
    use sqlx::Row;
    Ok(WebhookEventRow {
        id: row.try_get::<Uuid, _>("id")?,
        source: row.try_get("source")?,
        delivery_id: row.try_get("delivery_id")?,
        event: row.try_get("event")?,
        repo: row.try_get("repo")?,
        payload_sha256: row.try_get("payload_sha256")?,
        user_id: row.try_get::<Option<Uuid>, _>("user_id")?,
        status: row.try_get("status")?,
        received_at: row.try_get::<DateTime<Utc>, _>("received_at")?,
        processed_at: row.try_get::<Option<DateTime<Utc>>, _>("processed_at")?,
        error: row.try_get("error")?,
        event_summary: row.try_get("event_summary")?,
        run_id: row.try_get::<Option<Uuid>, _>("run_id")?,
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
    /// webhook drain supervisor (admin context, like the scheduler's
    /// `Schedules::due`).
    pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.pending(limit).await,
            WebhookEvents::Postgres(p) => p.pending(limit).await,
        }
    }

    /// Atomically claim one pending row for draining: `pending` →
    /// `processing`. Returns `Ok(true)` when this caller won the claim
    /// (the row transitioned), `Ok(false)` when another worker already
    /// claimed it. The drain claims BEFORE spawning the run so a crash
    /// mid-run never re-triggers the event (same contract as the
    /// scheduler's `Schedules::claim`).
    pub async fn claim(&self, id: Uuid) -> Result<bool, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.claim(id).await,
            WebhookEvents::Postgres(p) => p.claim(id).await,
        }
    }

    /// Record the run the drain launched: `processing` → `processed`,
    /// stamp `processed_at`, link `run_id`.
    pub async fn mark_processed(&self, id: Uuid, run_id: Uuid) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.mark_processed(id, run_id).await,
            WebhookEvents::Postgres(p) => p.mark_processed(id, run_id).await,
        }
    }

    /// Fail the event with a bounded reason (task deleted, graph no
    /// longer headless-runnable, launch error, stale, …): `processing`
    /// or `pending` → `failed`.
    pub async fn mark_failed(&self, id: Uuid, error: &str) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.mark_failed(id, error).await,
            WebhookEvents::Postgres(p) => p.mark_failed(id, error).await,
        }
    }

    /// Park the event as `ignored` (no binding match, or no resolved
    /// owner) — not an error, the event is simply not actionable.
    pub async fn mark_ignored(&self, id: Uuid) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.mark_ignored(id).await,
            WebhookEvents::Postgres(p) => p.mark_ignored(id).await,
        }
    }

    /// Fail-closed crash recovery: every `processing` row older than
    /// `secs` seconds moves to `failed`. A run that died mid-claim is
    /// never re-run (at-least-once duplicate runs are worse than a lost
    /// one); the row stays visible in the queue for the operator.
    /// Returns the number of rows swept.
    pub async fn sweep_stale_processing(&self, secs: i64) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.sweep_stale_processing(secs).await,
            WebhookEvents::Postgres(p) => p.sweep_stale_processing(secs).await,
        }
    }

    /// Cost guard: every `pending` row older than `hours` hours moves
    /// to `failed` (`stale event`) — a delivery accepted with `202` must
    /// not trickle into LLM runs for days. Returns the number swept.
    pub async fn sweep_old_pending(&self, hours: i64) -> Result<u64, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.sweep_old_pending(hours).await,
            WebhookEvents::Postgres(p) => p.sweep_old_pending(hours).await,
        }
    }

    /// The event a run was triggered by: the reverse
    /// of `mark_processed`, for the run view / audit link.
    pub async fn get_by_run(&self, run_id: Uuid) -> Result<Option<WebhookEventRow>, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.get_by_run(run_id).await,
            WebhookEvents::Postgres(p) => p.get_by_run(run_id).await,
        }
    }

    /// List webhook deliveries for a user, newest first, capped at
    /// `limit`. Optional `status` filter (exact match on
    /// `pending` / `processing` / `processed` / `failed` /
    /// `ignored`). Every query is scoped on `user_id`: rows with no
    /// resolved owner (`user_id IS NULL`) and foreign users' rows are
    /// never returned (X12 audit center).
    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        limit: i64,
        status: Option<&str>,
    ) -> Result<Vec<WebhookEventRow>, Error> {
        match self {
            WebhookEvents::Sqlite(s) => s.list_for_user(user_id, limit, status).await,
            WebhookEvents::Postgres(p) => p.list_for_user(user_id, limit, status).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::{Duration, Utc};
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
                "INSERT OR IGNORE INTO webhook_events (id, source, delivery_id, payload_sha256, event_summary) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(ev.id.to_string())
            .bind(&ev.source)
            .bind(&ev.delivery_id)
            .bind(&ev.payload_sha256)
            .bind(&ev.event_summary)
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
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE source = ? AND delivery_id = ?",
            )
            .bind(source)
            .bind(delivery_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_sqlite).transpose()
        }

        pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE status = 'pending' ORDER BY received_at ASC, id ASC LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_sqlite).collect()
        }

        pub async fn claim(&self, id: Uuid) -> Result<bool, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'processing' WHERE id = ? AND status = 'pending'",
            )
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn mark_processed(&self, id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'processed', processed_at = CURRENT_TIMESTAMP, run_id = ? WHERE id = ?",
            )
            .bind(run_id.to_string())
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn mark_failed(&self, id: Uuid, error: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = CURRENT_TIMESTAMP, error = ? WHERE id = ? AND status IN ('pending', 'processing')",
            )
            .bind(error)
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn mark_ignored(&self, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'ignored', processed_at = CURRENT_TIMESTAMP WHERE id = ? AND status IN ('pending', 'processing')",
            )
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn sweep_stale_processing(&self, secs: i64) -> Result<u64, Error> {
            let cutoff = (Utc::now() - Duration::seconds(secs))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = CURRENT_TIMESTAMP, error = 'drain crashed' WHERE status = 'processing' AND received_at < ?",
            )
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn sweep_old_pending(&self, hours: i64) -> Result<u64, Error> {
            let cutoff = (Utc::now() - Duration::hours(hours))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = CURRENT_TIMESTAMP, error = 'stale event' WHERE status = 'pending' AND received_at < ?",
            )
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn get_by_run(&self, run_id: Uuid) -> Result<Option<WebhookEventRow>, Error> {
            let row = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE run_id = ?",
            )
            .bind(run_id.to_string())
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_sqlite).transpose()
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
            status: Option<&str>,
        ) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id \
                 FROM webhook_events \
                 WHERE user_id = ? \
                   AND (? IS NULL OR status = ?) \
                 ORDER BY received_at DESC, id DESC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(status)
            .bind(status)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_sqlite).collect()
        }
    }
}

pub(crate) mod postgres {
    use chrono::{Duration, Utc};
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
                "INSERT INTO webhook_events (id, source, delivery_id, payload_sha256, event_summary) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (source, delivery_id) DO NOTHING",
            )
            .bind(ev.id)
            .bind(&ev.source)
            .bind(&ev.delivery_id)
            .bind(&ev.payload_sha256)
            .bind(&ev.event_summary)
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
            .bind(user_id)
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
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE source = $1 AND delivery_id = $2",
            )
            .bind(source)
            .bind(delivery_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_pg).transpose()
        }

        pub async fn pending(&self, limit: i64) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE status = 'pending' ORDER BY received_at ASC, id ASC LIMIT $1",
            )
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_pg).collect()
        }

        pub async fn claim(&self, id: Uuid) -> Result<bool, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'processing' WHERE id = $1 AND status = 'pending'",
            )
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected() == 1)
        }

        pub async fn mark_processed(&self, id: Uuid, run_id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'processed', processed_at = NOW(), run_id = $1 WHERE id = $2",
            )
            .bind(run_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn mark_failed(&self, id: Uuid, error: &str) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = NOW(), error = $1 WHERE id = $2 AND status IN ('pending', 'processing')",
            )
            .bind(error)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn mark_ignored(&self, id: Uuid) -> Result<u64, Error> {
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'ignored', processed_at = NOW() WHERE id = $1 AND status IN ('pending', 'processing')",
            )
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn sweep_stale_processing(&self, secs: i64) -> Result<u64, Error> {
            let cutoff = Utc::now() - Duration::seconds(secs);
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = NOW(), error = 'drain crashed' WHERE status = 'processing' AND received_at < $1",
            )
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn sweep_old_pending(&self, hours: i64) -> Result<u64, Error> {
            let cutoff = Utc::now() - Duration::hours(hours);
            let res = sqlx::query(
                "UPDATE webhook_events SET status = 'failed', processed_at = NOW(), error = 'stale event' WHERE status = 'pending' AND received_at < $1",
            )
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
            Ok(res.rows_affected())
        }

        pub async fn get_by_run(&self, run_id: Uuid) -> Result<Option<WebhookEventRow>, Error> {
            let row = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id FROM webhook_events WHERE run_id = $1",
            )
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
            row.as_ref().map(row_to_webhook_pg).transpose()
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
            status: Option<&str>,
        ) -> Result<Vec<WebhookEventRow>, Error> {
            let rows = sqlx::query(
                "SELECT id, source, delivery_id, event, repo, payload_sha256, user_id, status, received_at, processed_at, error, event_summary, run_id \
                 FROM webhook_events \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL OR status = $2) \
                 ORDER BY received_at DESC, id DESC \
                 LIMIT $3",
            )
            .bind(user_id)
            .bind(status)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_webhook_pg).collect()
        }
    }
}
