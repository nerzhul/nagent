//! Auth events repository.
//!
//! ## Audit row kinds
//!
//! Every per-user action through the auth subtree writes one row
//! to `auth_events`. The `kind` column is the discriminator; the
//! `target_service` column carries the integration id when the
//! event is scoped to a credential vault row (currently `caldav`,
//! `x_account`, or `memory`).
//!
//! | `kind`                        | `target_service` | Emitted by                                |
//! |-------------------------------|------------------|-------------------------------------------|
//! | `login_success`               | (none)           | `auth::routes::login_handler`             |
//! | `login_failure`               | (none)           | `auth::routes::login_handler`             |
//! | `logout`                      | (none)           | `auth::routes::logout_handler`            |
//! | `credential_access`          | service id       | `credentials::resolver` (read or write)   |
//! | `credential_missing`          | service id       | `credentials::resolver` (no row)         |
//! | `credential_decrypt_failed`   | service id       | `credentials::resolver` (AES-GCM auth)    |
//! | `memory_store`                | `memory`         | `memories::adapter` |
//! | `memory_recall`               | `memory`         | `memories::adapter` |
//! | `memory_forget`               | `memory`         | `memories::adapter` |
//! | `memory_inject`               | `memory`         | reserved for follow-up per-row throttling|
//! | `memory_decrypt_failed`       | `memory`         | `memories::adapter` (AES-GCM auth)        |
//! | `tool_permission_grant`       | tool name        | `llm::permission` intercept |
//! | `tool_permission_revoke`      | tool name        | `tool_permissions::routes`  |
//!
//! Rows are appended by the `record_event` helper, which fires the
//! insert on a `tokio::spawn` so a slow DB never blocks the hot path.
//! All errors are logged at WARN; the caller's response is
//! unaffected.
//!
//! ## Reads (X12 audit center)
//!
//! [`Events::list_for_user`] powers the read-only audit center: one
//! user's rows, newest first, capped at `limit`, with optional exact
//! `kind` and RFC 3339 `since` filters. Every query is
//! `user_id`-scoped, so a foreign user's rows are invisible.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::error::Error;
use crate::pool::AnyPool;
use crate::types::{AuthEventRow, NewAuthEvent};
use crate::webhook_events::parse_ts_opt;

fn row_to_auth_sqlite(row: &sqlx::sqlite::SqliteRow) -> Result<AuthEventRow, Error> {
    use sqlx::Row;
    Ok(AuthEventRow {
        id: Uuid::parse_str(&row.try_get::<String, _>("id")?)?,
        user_id: row
            .try_get::<Option<String>, _>("user_id")?
            .map(|s| Uuid::parse_str(&s))
            .transpose()?,
        kind: row.try_get("kind")?,
        provider: row.try_get("provider")?,
        ip: row.try_get("ip")?,
        user_agent: row.try_get("user_agent")?,
        target_service: row.try_get("target_service")?,
        occurred_at: parse_ts_opt(row.try_get::<Option<String>, _>("occurred_at")?)
            .unwrap_or_else(Utc::now),
    })
}

fn row_to_auth_pg(row: &sqlx::postgres::PgRow) -> Result<AuthEventRow, Error> {
    use sqlx::Row;
    Ok(AuthEventRow {
        id: row.try_get("id")?,
        user_id: row.try_get("user_id")?,
        kind: row.try_get("kind")?,
        provider: row.try_get("provider")?,
        ip: row.try_get("ip")?,
        user_agent: row.try_get("user_agent")?,
        target_service: row.try_get("target_service")?,
        occurred_at: row.try_get("occurred_at")?,
    })
}

/// Parse a caller-supplied `since` filter. Accepts RFC 3339 (the
/// wire contract) and the `%Y-%m-%d %H:%M:%S` shape sqlite's
/// `CURRENT_TIMESTAMP` default writes, so an operator can paste
/// either form. Returns [`Error::BadRequest`] on anything else —
/// the audit center surfaces it as a 400 instead of silently
/// dropping the filter.
fn parse_since(s: &str) -> Result<DateTime<Utc>, Error> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").map(|n| n.and_utc())
        })
        .map_err(|_| Error::BadRequest("since must be an RFC 3339 timestamp".into()))
}

#[derive(Debug, Clone)]
pub enum Events {
    Sqlite(sqlite::SqliteEvents),
    Postgres(postgres::PgEvents),
}

impl Events {
    pub fn new(pool: &AnyPool) -> Self {
        match pool {
            AnyPool::Sqlite(p) => Self::Sqlite(sqlite::SqliteEvents::new(p.clone())),
            AnyPool::Postgres(p) => Self::Postgres(postgres::PgEvents::new(p.clone())),
        }
    }

    /// Best-effort: a failure to insert the audit row is logged but
    /// never propagated back to the caller.
    pub fn record(&self, event: NewAuthEvent) {
        match self {
            Events::Sqlite(s) => s.record(event),
            Events::Postgres(s) => s.record(event),
        }
    }

    /// List auth events for a user, newest first, capped at `limit`.
    /// Optional `kind` filter (exact match). Optional `since` filter
    /// (RFC 3339 timestamp). Every query is scoped on `user_id`: a
    /// foreign user's rows are never returned (X12 audit center).
    pub async fn list_for_user(
        &self,
        user_id: Uuid,
        limit: i64,
        kind: Option<&str>,
        since: Option<&str>,
    ) -> Result<Vec<AuthEventRow>, Error> {
        match self {
            Events::Sqlite(s) => s.list_for_user(user_id, limit, kind, since).await,
            Events::Postgres(p) => p.list_for_user(user_id, limit, kind, since).await,
        }
    }
}

pub(crate) mod sqlite {
    use chrono::Utc;
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{AuthEventRow, NewAuthEvent};

    use super::{parse_since, row_to_auth_sqlite};

    #[derive(Clone, Debug)]
    pub struct SqliteEvents {
        pub pool: SqlitePool,
    }

    impl SqliteEvents {
        pub(crate) fn new(pool: SqlitePool) -> Self {
            Self { pool }
        }

        pub fn record(&self, event: NewAuthEvent) {
            let pool = self.pool.clone();
            tokio::spawn(async move {
                let id = Uuid::new_v4();
                let res = sqlx::query(
                    "INSERT INTO auth_events (id, user_id, kind, provider, ip, user_agent, target_service, occurred_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(id.to_string())
                .bind(event.user_id.map(|u| u.to_string()))
                .bind(&event.kind)
                .bind(&event.provider)
                .bind(event.ip.as_deref())
                .bind(event.user_agent.as_deref())
                .bind(event.target_service.as_deref())
                .bind(Utc::now().to_rfc3339())
                .execute(&pool)
                .await;
                if let Err(e) = res {
                    tracing::warn!(error = %e, "failed to write auth_events row");
                }
            });
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
            kind: Option<&str>,
            since: Option<&str>,
        ) -> Result<Vec<AuthEventRow>, Error> {
            // `occurred_at` is RFC 3339 TEXT on sqlite: re-emit the
            // parsed `since` through `to_rfc3339()` so the
            // comparison matches the stored `Utc::now().to_rfc3339()`
            // rows byte for byte. Optional filters ride the
            // `(? IS NULL OR …)` pattern (same shape as
            // `memories::list_meta_page`): the bound parameter is
            // repeated, so the statement is static and injection-safe.
            let since_str = since.map(parse_since).transpose()?.map(|d| d.to_rfc3339());
            let rows = sqlx::query(
                "SELECT id, user_id, kind, provider, ip, user_agent, target_service, occurred_at \
                 FROM auth_events \
                 WHERE user_id = ? \
                   AND (? IS NULL OR kind = ?) \
                   AND (? IS NULL OR occurred_at >= ?) \
                 ORDER BY occurred_at DESC, id DESC \
                 LIMIT ?",
            )
            .bind(user_id.to_string())
            .bind(kind)
            .bind(kind)
            .bind(since_str.as_deref())
            .bind(since_str.as_deref())
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_auth_sqlite).collect()
        }
    }
}

pub(crate) mod postgres {
    use sqlx::PgPool;
    use uuid::Uuid;

    use crate::error::Error;
    use crate::types::{AuthEventRow, NewAuthEvent};

    use super::{parse_since, row_to_auth_pg};

    #[derive(Clone, Debug)]
    pub struct PgEvents {
        pub pool: PgPool,
    }

    impl PgEvents {
        pub(crate) fn new(pool: PgPool) -> Self {
            Self { pool }
        }

        pub fn record(&self, event: NewAuthEvent) {
            let pool = self.pool.clone();
            tokio::spawn(async move {
                let id = Uuid::new_v4();
                let res = sqlx::query(
                    "INSERT INTO auth_events (id, user_id, kind, provider, ip, user_agent, target_service, occurred_at) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())",
                )
                .bind(id)
                .bind(event.user_id)
                .bind(&event.kind)
                .bind(&event.provider)
                .bind(event.ip.as_deref())
                .bind(event.user_agent.as_deref())
                .bind(event.target_service.as_deref())
                .execute(&pool)
                .await;
                if let Err(e) = res {
                    tracing::warn!(error = %e, "failed to write auth_events row");
                }
            });
        }

        pub async fn list_for_user(
            &self,
            user_id: Uuid,
            limit: i64,
            kind: Option<&str>,
            since: Option<&str>,
        ) -> Result<Vec<AuthEventRow>, Error> {
            let since_ts = since.map(parse_since).transpose()?;
            let rows = sqlx::query(
                "SELECT id, user_id, kind, provider, ip, user_agent, target_service, occurred_at \
                 FROM auth_events \
                 WHERE user_id = $1 \
                   AND ($2::text IS NULL OR kind = $2) \
                   AND ($3::timestamptz IS NULL OR occurred_at >= $3) \
                 ORDER BY occurred_at DESC, id DESC \
                 LIMIT $4",
            )
            .bind(user_id)
            .bind(kind)
            .bind(since_ts)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_auth_pg).collect()
        }
    }
}
