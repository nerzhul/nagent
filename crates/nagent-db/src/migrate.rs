//! Migration runner shared by both engines.
//!
//! The migration files live under `src/migrations/sqlite/` and
//! `src/migrations/postgres/` so every domain table is owned by
//! exactly one migration per engine. Each migration filename encodes
//! its order (`0001_baseline`, `0002_…`); this module is the single
//! place that knows how to apply, inspect and reverse them.
//!
//! ## Squash policy (plan 1797500000001, C1)
//!
//! Migrations are periodically squashed into a single baseline file
//! (`0001_baseline` = the full schema up to the squash point); the
//! migrations after the point stay as incrementals (renumbered from
//! `0002`). [`ensure_baseline_compat`] reconciles databases that
//! still carry the pre-squash numbering before the migrator runs, so
//! `nagent migrate up` works on both fresh and pre-squash databases.
//!
//! ## Layering note
//!
//! The server-side `AuthStore` delegates its `migrate`,
//! `migration_status` and `revert_to` methods here. The CLI
//! (`nagent-server migrate …`) and the boot path go through the
//! wrapper, so the migration runner only has to be correct once.

use sqlx::migrate::{MigrationType, Migrator};

use crate::error::Error;
use crate::pool::AnyPool;
pub use crate::types::{MigrationRow, MigrationStatus};

/// Embedded `sqlx::migrate!` macro output. Reads the SQL files at
/// compile time and bakes them into the binary; no filesystem
/// access at runtime. Each engine has its own directory because the
/// SQL dialects differ (BYTEA vs BLOB, placeholder syntax, default
/// expressions).
#[cfg(feature = "db-sqlite")]
static SQLITE_MIGRATOR: Migrator = sqlx::migrate!("./src/migrations/sqlite");

#[cfg(feature = "db-postgres")]
static POSTGRES_MIGRATOR: Migrator = sqlx::migrate!("./src/migrations/postgres");

/// Last pre-squash migration version baked into `0001_baseline`
/// (old `0040_chat_sessions_archived`). A pre-squash database must
/// have reached at least this version for the baseline to represent
/// its applied state — anything below needs the old binary first.
const SQUASH_POINT: i64 = 40;

/// Version offset of the renumbering: pre-squash `41..=50` became
/// `2..=11`, i.e. `new = old - 39`. The file contents (and therefore
/// the sqlx checksums) are unchanged, so renumbered rows keep their
/// recorded checksums.
const RENUMBER_OFFSET: i64 = 39;

/// Highest pre-squash version. Rows above it belong to neither the
/// old nor the new fileset — a corruption signal, not something to
/// guess at.
const LAST_PRE_SQUASH_VERSION: i64 = 50;

/// Run the migrations directory against `pool`. Idempotent — sqlx
/// tracks which migrations have already been applied in the
/// `_sqlx_migrations` table it creates on first run. Pre-squash
/// databases are reconciled by [`ensure_baseline_compat`] first.
pub async fn run(pool: &AnyPool) -> Result<(), Error> {
    ensure_baseline_compat(pool).await?;
    match pool {
        #[cfg(feature = "db-sqlite")]
        AnyPool::Sqlite(p) => SQLITE_MIGRATOR
            .run(p)
            .await
            .map_err(|e| Error::Internal(format!("sqlite migrations failed: {e}"))),
        #[cfg(feature = "db-postgres")]
        AnyPool::Postgres(p) => POSTGRES_MIGRATOR
            .run(p)
            .await
            .map_err(|e| Error::Internal(format!("postgres migrations failed: {e}"))),
        #[allow(unreachable_patterns)]
        _ => Err(Error::Internal("no database driver compiled in".into())),
    }
}

/// What [`compat_validate`] decided for a pre-squash database.
#[derive(Debug, PartialEq, Eq)]
enum CompatDecision {
    /// Fresh database (no rows) or a database already on the squashed
    /// fileset — nothing to rewrite.
    NoOp,
    /// Pre-squash database at a shoppable version: rewrite the
    /// bookkeeping rows so the squashed migrator sees them as
    /// applied. Carries the baseline's description + checksum (the
    /// values version 1 must be rewritten to).
    Rewrite {
        description: String,
        checksum: Vec<u8>,
    },
}

/// Pure decision logic for the baseline compatibility shim — the
/// per-engine async wrappers differ only in how they read the rows
/// and run the SQL, so every judgement call lives here (and is
/// unit-tested without a database).
///
/// `applied` holds `(version, checksum)` of every `_sqlx_migrations`
/// row; `expected` holds the squashed fileset's `(version,
/// description, checksum)` for the UP migrations, sorted by version.
fn compat_validate(
    applied: &[(i64, Vec<u8>)],
    expected: &[(i64, String, Vec<u8>)],
) -> Result<CompatDecision, Error> {
    if applied.is_empty() {
        // Fresh database — the migrator applies everything.
        return Ok(CompatDecision::NoOp);
    }
    let baseline = expected
        .first()
        .ok_or_else(|| Error::Internal("empty migration fileset".into()))?;
    let row1 = applied.iter().find(|(v, _)| *v == 1).ok_or_else(|| {
        Error::Internal("_sqlx_migrations has rows but no version 1 — corrupted bookkeeping".into())
    })?;

    if row1.1 == baseline.2 {
        // Already on the squashed fileset (version 1 carries the
        // baseline checksum). Applied rows outside the fileset are
        // ignored by sqlx, so nothing to do.
        return Ok(CompatDecision::NoOp);
    }

    // Pre-squash database: version 1 still carries the old
    // `0001_init` checksum.
    let max_version = applied.iter().map(|(v, _)| *v).max().unwrap_or(0);
    if max_version > LAST_PRE_SQUASH_VERSION {
        return Err(Error::Internal(format!(
            "_sqlx_migrations carries version {max_version}, beyond both the pre-squash \
             set (max {LAST_PRE_SQUASH_VERSION}) and the squashed one — refusing to guess"
        )));
    }
    if max_version < SQUASH_POINT {
        return Err(Error::Internal(format!(
            "database was migrated with the pre-squash migration set but stopped at \
             version {max_version}; the squashed baseline (which replaces versions 1..={SQUASH_POINT}) \
             requires the database to be at version {SQUASH_POINT} or above. Migrate it with the \
             previous binary (or restore a post-{SQUASH_POINT} backup) before upgrading."
        )));
    }

    Ok(CompatDecision::Rewrite {
        description: baseline.1.clone(),
        checksum: baseline.2.clone(),
    })
}

/// Reconcile a pre-squash database with the squashed fileset before
/// [`run`] hands over to sqlx. Fresh and already-squashed databases
/// pass through untouched; pre-squash databases below the squash
/// point fail closed with an operator-actionable message.
async fn ensure_baseline_compat(pool: &AnyPool) -> Result<(), Error> {
    match pool {
        #[cfg(feature = "db-sqlite")]
        AnyPool::Sqlite(p) => sqlite_compat(p).await,
        #[cfg(feature = "db-postgres")]
        AnyPool::Postgres(p) => postgres_compat(p).await,
        #[allow(unreachable_patterns)]
        _ => Ok(()),
    }
}

/// The squashed fileset's UP migrations: `(version, description,
/// checksum)` sorted by version. `Migrator::iter()` also yields the
/// DOWN halves — filtered out here.
fn expected_up_rows(migrator: &Migrator) -> Vec<(i64, String, Vec<u8>)> {
    let mut rows: Vec<(i64, String, Vec<u8>)> = migrator
        .iter()
        .filter(|m| m.migration_type == MigrationType::ReversibleUp)
        .map(|m| (m.version, m.description.to_string(), m.checksum.to_vec()))
        .collect();
    rows.sort_by_key(|(v, _, _)| *v);
    rows
}

#[cfg(feature = "db-sqlite")]
async fn sqlite_compat(pool: &SqlitePool) -> Result<(), Error> {
    use sqlx::Row;

    // Read the bookkeeping rows; a missing table means a fresh DB.
    let rows = sqlx::query("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool)
        .await;
    let applied: Vec<(i64, Vec<u8>)> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>((
                    r.try_get::<i64, _>("version")?,
                    r.try_get::<Vec<u8>, _>("checksum")?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(Error::Database)?,
        Err(sqlx::Error::Database(db_err)) if is_table_missing(&*db_err) => Vec::new(),
        Err(e) => return Err(Error::Database(e)),
    };

    let decision = compat_validate(&applied, &expected_up_rows(&SQLITE_MIGRATOR))?;
    let CompatDecision::Rewrite {
        description,
        checksum,
    } = decision
    else {
        return Ok(());
    };

    let mut tx = pool.begin().await.map_err(Error::Database)?;
    // Versions 2..=SQUASH_POINT are superseded by the baseline (all
    // applied — the database reached the squash point). Version 1 is
    // never deleted; it is rewritten to the baseline below.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version > 1 AND version <= ?")
        .bind(SQUASH_POINT)
        .execute(&mut *tx)
        .await
        .map_err(Error::Database)?;
    // Old 41..=50 → new 2..=11. Content (and checksums) unchanged.
    // `version > RENUMBER_OFFSET` (39) is safe because the delete
    // above already removed version 40 (inside the baseline).
    sqlx::query(
        "UPDATE _sqlx_migrations SET version = version - ? \
         WHERE version > ? AND version <= ?",
    )
    .bind(RENUMBER_OFFSET)
    .bind(RENUMBER_OFFSET)
    .bind(LAST_PRE_SQUASH_VERSION)
    .execute(&mut *tx)
    .await
    .map_err(Error::Database)?;
    // Version 1 now denotes the baseline file.
    sqlx::query("UPDATE _sqlx_migrations SET description = ?, checksum = ? WHERE version = 1")
        .bind(description)
        .bind(checksum)
        .execute(&mut *tx)
        .await
        .map_err(Error::Database)?;
    tx.commit().await.map_err(Error::Database)?;
    tracing::info!("migrations: reconciled a pre-squash database with the squashed baseline");
    Ok(())
}

#[cfg(feature = "db-postgres")]
async fn postgres_compat(pool: &PgPool) -> Result<(), Error> {
    use sqlx::Row;

    let rows = sqlx::query("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool)
        .await;
    let applied: Vec<(i64, Vec<u8>)> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>((
                    r.try_get::<i64, _>("version")?,
                    r.try_get::<Vec<u8>, _>("checksum")?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(Error::Database)?,
        Err(sqlx::Error::Database(db_err)) if is_table_missing(&*db_err) => Vec::new(),
        Err(e) => return Err(Error::Database(e)),
    };

    let decision = compat_validate(&applied, &expected_up_rows(&POSTGRES_MIGRATOR))?;
    let CompatDecision::Rewrite {
        description,
        checksum,
    } = decision
    else {
        return Ok(());
    };

    let mut tx = pool.begin().await.map_err(Error::Database)?;
    // Versions 2..=SQUASH_POINT are superseded by the baseline (all
    // applied — the database reached the squash point). Version 1 is
    // never deleted; it is rewritten to the baseline below.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version > 1 AND version <= $1")
        .bind(SQUASH_POINT)
        .execute(&mut *tx)
        .await
        .map_err(Error::Database)?;
    // Old 41..=50 → new 2..=11. Content (and checksums) unchanged.
    // `version > RENUMBER_OFFSET` (39) is safe because the delete
    // above already removed version 40 (inside the baseline).
    sqlx::query(
        "UPDATE _sqlx_migrations SET version = version - $1 \
         WHERE version > $2 AND version <= $3",
    )
    .bind(RENUMBER_OFFSET)
    .bind(RENUMBER_OFFSET)
    .bind(LAST_PRE_SQUASH_VERSION)
    .execute(&mut *tx)
    .await
    .map_err(Error::Database)?;
    // Version 1 now denotes the baseline file.
    sqlx::query("UPDATE _sqlx_migrations SET description = $1, checksum = $2 WHERE version = 1")
        .bind(description)
        .bind(checksum)
        .execute(&mut *tx)
        .await
        .map_err(Error::Database)?;
    tx.commit().await.map_err(Error::Database)?;
    tracing::info!("migrations: reconciled a pre-squash database with the squashed baseline");
    Ok(())
}

/// Inspect `_sqlx_migrations` and cross-reference it against the
/// embedded per-engine migrator static to surface the applied /
/// pending split. Returns an empty `applied` set when the table does
/// not exist yet (fresh DB), so the `migrate status` CLI prints "all
/// pending" rather than crashing on a brand-new install.
pub async fn status(pool: &AnyPool) -> Result<MigrationStatus, Error> {
    match pool {
        AnyPool::Sqlite(p) => sqlite_status(p).await,
        AnyPool::Postgres(p) => postgres_status(p).await,
    }
}

/// Roll back every applied migration with a version strictly
/// greater than `target_version`. `target_version` itself stays
/// applied (sqlx 0.8.6 semantics — see `Migrator::undo`).
pub async fn revert_to(pool: &AnyPool, target_version: i64) -> Result<(), Error> {
    match pool {
        #[cfg(feature = "db-sqlite")]
        AnyPool::Sqlite(p) => SQLITE_MIGRATOR
            .undo(p, target_version)
            .await
            .map_err(|e| Error::Internal(format!("sqlite migrations undo failed: {e}"))),
        #[cfg(feature = "db-postgres")]
        AnyPool::Postgres(p) => POSTGRES_MIGRATOR
            .undo(p, target_version)
            .await
            .map_err(|e| Error::Internal(format!("postgres migrations undo failed: {e}"))),
        #[allow(unreachable_patterns)]
        _ => Err(Error::Internal("no database driver compiled in".into())),
    }
}

async fn sqlite_status(pool: &SqlitePool) -> Result<MigrationStatus, Error> {
    use sqlx::Row;

    let rows = sqlx::query(
        "SELECT version, description FROM _sqlx_migrations \
         WHERE success = 1 ORDER BY version",
    )
    .fetch_all(pool)
    .await;
    let applied: Vec<MigrationRow> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>(MigrationRow {
                    version: r.try_get::<i64, _>("version")?,
                    description: r.try_get::<String, _>("description")?,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(Error::Database)?,
        Err(sqlx::Error::Database(db_err)) if is_table_missing(&*db_err) => Vec::new(),
        Err(e) => return Err(Error::Database(e)),
    };

    let applied_versions: std::collections::HashSet<i64> =
        applied.iter().map(|r| r.version).collect();
    let mut pending: Vec<MigrationRow> = Vec::new();
    let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for m in SQLITE_MIGRATOR.iter() {
        if applied_versions.contains(&m.version) {
            continue;
        }
        if !seen.insert(m.version) {
            continue;
        }
        pending.push(MigrationRow {
            version: m.version,
            description: m.description.to_string(),
        });
    }
    pending.sort_by_key(|r| r.version);
    let highest_applied = applied.iter().map(|r| r.version).max();
    Ok(MigrationStatus {
        applied,
        pending,
        highest_applied,
    })
}

async fn postgres_status(pool: &PgPool) -> Result<MigrationStatus, Error> {
    use sqlx::Row;

    let rows = sqlx::query(
        "SELECT version, description FROM _sqlx_migrations \
         WHERE success = true ORDER BY version",
    )
    .fetch_all(pool)
    .await;
    let applied: Vec<MigrationRow> = match rows {
        Ok(rows) => rows
            .into_iter()
            .map(|r| {
                Ok::<_, sqlx::Error>(MigrationRow {
                    version: r.try_get::<i64, _>("version")?,
                    description: r.try_get::<String, _>("description")?,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(Error::Database)?,
        Err(sqlx::Error::Database(db_err)) if is_table_missing(&*db_err) => Vec::new(),
        Err(e) => return Err(Error::Database(e)),
    };

    let applied_versions: std::collections::HashSet<i64> =
        applied.iter().map(|r| r.version).collect();
    let mut pending: Vec<MigrationRow> = Vec::new();
    let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for m in POSTGRES_MIGRATOR.iter() {
        if applied_versions.contains(&m.version) {
            continue;
        }
        if !seen.insert(m.version) {
            continue;
        }
        pending.push(MigrationRow {
            version: m.version,
            description: m.description.to_string(),
        });
    }
    pending.sort_by_key(|r| r.version);
    let highest_applied = applied.iter().map(|r| r.version).max();
    Ok(MigrationStatus {
        applied,
        pending,
        highest_applied,
    })
}

use sqlx::{PgPool, SqlitePool};

fn is_table_missing(db_err: &dyn sqlx::error::DatabaseError) -> bool {
    // sqlx doesn't surface a clean "table doesn't exist" variant.
    // The signal differs per engine:
    // - Postgres: SQLSTATE 42S02 (undefined_table).
    // - SQLite: code 1 (SQLITE_ERROR) with a "no such table"
    // message — the SQLSTATE mapping is not consistent across
    // versions, so the message text is the portable fallback.
    db_err.code().as_deref() == Some("42S02")
        || db_err.message().contains("no such table")
        || db_err.message().contains("no such view")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_status_helpers() {
        let mut s = MigrationStatus::default();
        assert!(s.is_empty());
        assert!(!s.has_pending());
        s.pending.push(MigrationRow {
            version: 1,
            description: "init".into(),
        });
        assert!(s.has_pending());
        // `is_empty()` reflects the `applied` set only — pending
        // entries don't change it.
        assert!(s.is_empty());

        s.applied.push(MigrationRow {
            version: 1,
            description: "init".into(),
        });
        s.pending.clear();
        assert!(!s.is_empty());
        assert!(!s.has_pending());
    }

    // ----------------------------------------------------------------
    // C1 — baseline compatibility shim (pure decision logic)
    // ----------------------------------------------------------------

    #[cfg(feature = "db-sqlite")]
    fn squashed_expectations() -> Vec<(i64, String, Vec<u8>)> {
        expected_up_rows(&SQLITE_MIGRATOR)
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_fresh_database_is_a_noop() {
        assert_eq!(
            compat_validate(&[], &squashed_expectations()).unwrap(),
            CompatDecision::NoOp
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_new_fileset_database_is_a_noop() {
        let expected = squashed_expectations();
        // A database already migrated with the squashed fileset: row
        // 1 carries the baseline checksum.
        let applied: Vec<(i64, Vec<u8>)> = expected
            .iter()
            .take(5)
            .map(|(v, _, c)| (*v, c.clone()))
            .collect();
        assert_eq!(
            compat_validate(&applied, &expected).unwrap(),
            CompatDecision::NoOp
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_pre_squash_at_40_rewrites_to_baseline() {
        let expected = squashed_expectations();
        let legacy = b"legacy-pre-squash".to_vec();
        let applied: Vec<(i64, Vec<u8>)> =
            (1..=SQUASH_POINT).map(|v| (v, legacy.clone())).collect();
        let baseline = &expected[0];
        assert_eq!(
            compat_validate(&applied, &expected).unwrap(),
            CompatDecision::Rewrite {
                description: baseline.1.clone(),
                checksum: baseline.2.clone(),
            }
        );
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_pre_squash_at_50_rewrites_too() {
        let expected = squashed_expectations();
        let legacy = b"legacy-pre-squash".to_vec();
        let mut applied: Vec<(i64, Vec<u8>)> = (1..=LAST_PRE_SQUASH_VERSION)
            .map(|v| (v, legacy.clone()))
            .collect();
        // Rows 41..=50 carry the true checksums of the renumbered
        // incrementals (their file contents are unchanged) — the
        // decision must not depend on that, but model it anyway.
        for (old_version, row) in applied.iter_mut().skip(40) {
            if let Some((_, _, c)) = expected
                .iter()
                .find(|(nv, _, _)| *nv + RENUMBER_OFFSET == *old_version)
            {
                *row = c.clone();
            }
        }
        assert!(matches!(
            compat_validate(&applied, &expected).unwrap(),
            CompatDecision::Rewrite { .. }
        ));
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_pre_squash_below_the_squash_point_fails_closed() {
        let expected = squashed_expectations();
        let legacy = b"legacy-pre-squash".to_vec();
        let applied: Vec<(i64, Vec<u8>)> = (1..=23).map(|v| (v, legacy.clone())).collect();
        let err = compat_validate(&applied, &expected).unwrap_err();
        let Error::Internal(msg) = &err else {
            panic!("expected Internal, got {err:?}");
        };
        assert!(msg.contains("stopped at version 23"), "{msg}");
        assert!(msg.contains("previous binary"), "{msg}");
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_beyond_both_filesets_fails_closed() {
        let expected = squashed_expectations();
        let legacy = b"legacy-pre-squash".to_vec();
        let applied: Vec<(i64, Vec<u8>)> = (1..=51).map(|v| (v, legacy.clone())).collect();
        let err = compat_validate(&applied, &expected).unwrap_err();
        let Error::Internal(msg) = &err else {
            panic!("expected Internal, got {err:?}");
        };
        assert!(msg.contains("51"), "{msg}");
    }

    #[cfg(feature = "db-sqlite")]
    #[test]
    fn compat_validate_missing_row_one_is_corruption() {
        let expected = squashed_expectations();
        let legacy = b"legacy-pre-squash".to_vec();
        let applied = vec![(2i64, legacy.clone()), (3, legacy)];
        let err = compat_validate(&applied, &expected).unwrap_err();
        let Error::Internal(msg) = &err else {
            panic!("expected Internal, got {err:?}");
        };
        assert!(msg.contains("no version 1"), "{msg}");
    }

    // ----------------------------------------------------------------
    // C1 — baseline compatibility shim (database level, sqlite)
    // ----------------------------------------------------------------

    /// A pool over a private in-memory database. `max_connections(1)`
    /// pins the single connection so every statement sees the same
    /// `:memory:` database.
    #[cfg(feature = "db-sqlite")]
    async fn compat_test_pool() -> SqlitePool {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool")
    }

    /// Recreate the pre-squash state: the baseline schema (the full
    /// schema as of old 0040) plus the bookkeeping rows the old
    /// migrator would have left. `up_to` selects how far the fake
    /// history goes (40 = stopped at the squash point, 50 = fully
    /// migrated). Rows 41..=50 carry the TRUE checksums of the
    /// renumbered incrementals — their file contents are unchanged,
    /// exactly like a real pre-squash database.
    #[cfg(feature = "db-sqlite")]
    async fn seed_pre_squash_state(pool: &SqlitePool, up_to: i64) {
        sqlx::query(sqlx::AssertSqlSafe(include_str!(
            "./migrations/sqlite/0001_baseline.up.sql"
        )))
        .execute(pool)
        .await
        .expect("baseline schema applies");
        // sqlx creates `_sqlx_migrations` on the migrator's first
        // run; replicate its sqlite DDL so the fake rows have a home.
        sqlx::query(
            "CREATE TABLE _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(pool)
        .await
        .expect("bookkeeping table");
        let expected = expected_up_rows(&SQLITE_MIGRATOR);
        let legacy = b"legacy-pre-squash".to_vec();
        for v in 1..=up_to {
            // Old 41..=50 are the renumbered incrementals: their
            // file contents (and therefore checksums) are unchanged,
            // so a real pre-squash database carries the new file's
            // checksum there. Everything else gets a legacy marker
            // that differs from the baseline checksum.
            let checksum = if v > SQUASH_POINT && v <= LAST_PRE_SQUASH_VERSION {
                expected
                    .iter()
                    .find(|(nv, _, _)| *nv == v - RENUMBER_OFFSET)
                    .map(|(_, _, c)| c.clone())
                    .unwrap_or_else(|| legacy.clone())
            } else {
                legacy.clone()
            };
            sqlx::query(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                 VALUES (?1, ?2, TRUE, ?3, 0)",
            )
            .bind(v)
            .bind(format!("legacy_{v}"))
            .bind(&checksum)
            .execute(pool)
            .await
            .expect("legacy bookkeeping row");
        }
    }

    /// A pre-squash database stopped at the squash point (old 0040):
    /// the shim rewrites version 1 to the baseline, drops the
    /// superseded versions 2..=40, and the migrator then applies the
    /// eleven incrementals on top of the baseline schema.
    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn pre_squash_database_at_the_squash_point_is_reconciled() {
        use sqlx::Row;
        let pool = compat_test_pool().await;
        seed_pre_squash_state(&pool, SQUASH_POINT).await;

        let any = AnyPool::Sqlite(pool.clone());
        run(&any).await.expect("shim + migrator must reconcile");

        let applied: Vec<i64> =
            sqlx::query("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("rows")
                .into_iter()
                .map(|r| r.get::<i64, _>("version"))
                .collect();
        assert_eq!(applied, (1..=13).collect::<Vec<_>>());
        // Version 1 now carries the baseline checksum, and the
        // incrementals' tables exist (0002 = the old reminders).
        let expected = expected_up_rows(&SQLITE_MIGRATOR);
        let row1 = sqlx::query("SELECT checksum FROM _sqlx_migrations WHERE version = 1")
            .fetch_one(&pool)
            .await
            .expect("row 1");
        let cksum: Vec<u8> = row1.get("checksum");
        assert_eq!(cksum, expected[0].2);
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'reminders'",
        )
        .fetch_all(&pool)
        .await
        .expect("sqlite_master");
        assert_eq!(tables, vec!["reminders".to_string()]);
    }

    /// A pre-squash database fully migrated (old 0050): the shim
    /// renumbers 41..=50 → 2..=11 (checksums already correct), drops
    /// the superseded versions, points version 1 at the baseline —
    /// and the migrator applies the post-squash incrementals (0012
    /// onward), leaving nothing pending.
    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn pre_squash_database_at_the_old_head_is_fully_applied() {
        use sqlx::Row;
        let pool = compat_test_pool().await;
        seed_pre_squash_state(&pool, LAST_PRE_SQUASH_VERSION).await;

        let any = AnyPool::Sqlite(pool.clone());
        run(&any).await.expect("shim + migrator must reconcile");

        let applied: Vec<i64> =
            sqlx::query("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("rows")
                .into_iter()
                .map(|r| r.get::<i64, _>("version"))
                .collect();
        assert_eq!(applied, (1..=13).collect::<Vec<_>>());
        // A second run is a clean no-op (idempotence).
        run(&any).await.expect("second run must be a no-op");
    }

    /// A pre-squash database stopped below the squash point cannot be
    /// reconciled — the baseline would silently skip the unapplied
    /// middle migrations. The shim must fail closed with an
    /// operator-actionable message.
    #[cfg(feature = "db-sqlite")]
    #[tokio::test]
    async fn pre_squash_database_below_the_squash_point_fails_closed() {
        let pool = compat_test_pool().await;
        seed_pre_squash_state(&pool, 23).await;

        let any = AnyPool::Sqlite(pool.clone());
        let err = run(&any).await.unwrap_err();
        let Error::Internal(msg) = &err else {
            panic!("expected Internal, got {err:?}");
        };
        assert!(msg.contains("stopped at version 23"), "{msg}");
    }
}
