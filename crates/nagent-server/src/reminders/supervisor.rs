//! Boot supervisor for the reminders subsystem. One loop, started from `app::build_app`, ticks every
//! `[reminders].tick_secs` seconds and claims due reminders from the
//! DB — the database is the source of truth for reminders, so restarts
//! and schedule edits need no in-memory sync (same posture as the
//! scheduler supervisor, `scheduler/supervisor.rs`).
//!
//! Claim semantics mirror the scheduler's: `pending` → `fired` moves
//! AT CLAIM TIME (the `mark_fired` UPDATE is guarded by
//! `status = 'pending'`), so a crash mid-dispatch never double-fires a
//! reminder. Timers are the in-memory exception: `TimerStore::take_due`
//! removes the entry before the broadcast, the same guarantee by
//! construction.
//!
//! Delivery: each claimed row is broadcast to the user's connected
//! browsers through the [`EventHub`]. When the user has no connection
//! the row stays `fired` + undelivered and the `/api/events` connect
//! handler pushes the catch-up set — a reminder that came due while
//! the tab was closed is never silently lost.
//!
//! There is deliberately no catch-up of MISSED ticks beyond the due
//! scan itself: the scan picks up every row whose `fire_at` has
//! passed (capped at `max_due_per_tick` per tick), so a server that
//! was down for an hour fires the backlog on the first tick instead of
//! skipping it — reminders are point-in-time notifications, unlike
//! cron schedules where a missed occurrence is meaningless.

use std::time::Duration;

use chrono::Utc;

use crate::reminders::RemindersState;
use crate::reminders::hub::ServerEvent;

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("database error: {0}")]
    Db(#[from] nagent_db::Error),
}

/// Supervisor loop. Never returns; spawned once at boot by
/// [`crate::reminders::start_supervisor`].
pub async fn run_supervisor(state: RemindersState) {
    let tick = Duration::from_secs(state.cfg.tick_secs.max(1));
    tracing::info!(
        tick_secs = state.cfg.tick_secs,
        "reminders: supervisor started"
    );
    loop {
        tokio::time::sleep(tick).await;
        match tick_once(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(dispatched = n, "reminders: dispatched due item(s)"),
            Err(e) => tracing::warn!(error = %e, "reminders: tick failed"),
        }
    }
}

/// One supervisor pass: claim due reminders, sweep due timers,
/// broadcast every dispatched item. Returns the number of items
/// dispatched. Exposed (not just the loop) so tests can drive a single
/// pass deterministically.
pub async fn tick_once(state: &RemindersState) -> Result<usize, SupervisorError> {
    let now = Utc::now();
    let mut dispatched = 0usize;

    // 1. Persisted reminders: due scan → atomic claim → broadcast.
    let due = state
        .store
        .admin()
        .reminders
        .due(now, state.cfg.max_due_per_tick)
        .await?;
    for row in due {
        // The claim is the dedup guard: a row already claimed by a
        // concurrent tick (or cancelled in between) returns None.
        let Some(claimed) = state
            .store
            .admin()
            .reminders
            .mark_fired(row.id, now)
            .await?
        else {
            continue;
        };
        let event = ServerEvent::ReminderDue {
            id: claimed.id,
            message: claimed.message.clone(),
            fire_at: nagent_db::reminders::fmt_ts(claimed.fire_at),
        };
        let reached = state.hub.broadcast(claimed.user_id, &event);
        if reached > 0 {
            // At least one browser received it — stamp the delivery so
            // the connect-time catch-up does not re-push it. When
            // nobody is connected the row stays undelivered on purpose.
            let _ = state
                .store
                .for_user(claimed.user_id)
                .reminders()
                .mark_delivered(claimed.id, Utc::now())
                .await;
        }
        // N7: persist the notification so the bell keeps a record even
        // when no browser was connected at fire time. Best-effort: a
        // failed insert never blocks the dispatch.
        let _ = state
            .store
            .for_user(claimed.user_id)
            .notifications()
            .insert(nagent_db::types::NewNotification {
                kind: "reminder".to_string(),
                title: "Reminder".to_string(),
                body: claimed.message.clone(),
                source_id: Some(claimed.id.to_string()),
            })
            .await;
        dispatched += 1;
    }

    // 2. In-memory timers: the sweep removes each due entry before the
    //    broadcast, so a timer can never fire twice.
    for entry in state.timers.take_due(now) {
        let event = ServerEvent::TimerDue {
            id: entry.id,
            message: entry.message.clone(),
            fire_at: nagent_db::reminders::fmt_ts(entry.fire_at),
        };
        state.hub.broadcast(entry.user_id, &event);
        dispatched += 1;
    }

    Ok(dispatched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RemindersConfig;
    use crate::reminders::hub::EventHub;
    use crate::reminders::timer_store::TimerStore;
    use std::sync::Arc;

    /// In-memory SQLite DB with the full migration set — the same
    /// helper shape the `nagent-db` integration tests use.
    async fn test_db() -> nagent_db::Db {
        let opts = nagent_db::DbOptions {
            backend: nagent_db::DbEngine::Sqlite,
            url: format!(
                "sqlite://file:reminders_sup_{}?mode=memory&cache=shared",
                uuid::Uuid::new_v4()
            ),
            max_connections: 1,
            auto_migrate: false,
        };
        let db = nagent_db::Db::connect(&opts)
            .await
            .expect("sqlite connects");
        db.migrate().await.expect("migrations apply");
        db
    }

    async fn seed_user(db: &nagent_db::Db, email: &str) -> uuid::Uuid {
        db.admin()
            .users
            .create(email, "Test", "local", Some(b"h"))
            .await
            .expect("user create")
    }

    fn state(db: nagent_db::Db, hub: EventHub, timers: TimerStore) -> RemindersState {
        RemindersState {
            store: db,
            timers: Arc::new(timers),
            hub: Arc::new(hub),
            cfg: RemindersConfig::default(),
        }
    }

    #[tokio::test]
    async fn tick_claims_due_reminder_and_broadcasts_when_connected() {
        let db = test_db().await;
        let user = seed_user(&db, "alice@example.com").await;
        let hub = EventHub::new();
        let timers = TimerStore::new();
        let st = state(db.clone(), hub.clone(), timers);

        let mut rx = hub.subscribe(user);
        db.for_user(user)
            .reminders()
            .create(nagent_db::types::NewReminder {
                message: "call Alice".to_string(),
                fire_at: Utc::now() - chrono::Duration::seconds(5),
            })
            .await
            .expect("create");

        let dispatched = tick_once(&st).await.expect("tick");
        assert_eq!(dispatched, 1);

        match rx.try_recv().expect("event pushed") {
            ServerEvent::ReminderDue { message, .. } => {
                assert_eq!(message, "call Alice");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Delivered: the row is fired AND stamped, so the catch-up
        // path will not re-push it.
        let rows = db.for_user(user).reminders().undelivered().await.unwrap();
        assert!(rows.is_empty());
        // A second tick finds nothing (the claim held).
        assert_eq!(tick_once(&st).await.expect("tick 2"), 0);
    }

    #[tokio::test]
    async fn disconnected_user_keeps_the_row_undelivered() {
        let db = test_db().await;
        let user = seed_user(&db, "alice@example.com").await;
        let hub = EventHub::new();
        let st = state(db.clone(), hub, TimerStore::new());

        db.for_user(user)
            .reminders()
            .create(nagent_db::types::NewReminder {
                message: "later".to_string(),
                fire_at: Utc::now() - chrono::Duration::seconds(5),
            })
            .await
            .expect("create");

        assert_eq!(tick_once(&st).await.expect("tick"), 1);
        // No connection → the row stays fired + undelivered for the
        // connect-time catch-up.
        let rows = db.for_user(user).reminders().undelivered().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "fired");
    }

    #[tokio::test]
    async fn future_reminders_are_not_touched() {
        let db = test_db().await;
        let user = seed_user(&db, "alice@example.com").await;
        let hub = EventHub::new();
        let st = state(db.clone(), hub.clone(), TimerStore::new());
        let mut rx = hub.subscribe(user);

        db.for_user(user)
            .reminders()
            .create(nagent_db::types::NewReminder {
                message: "not yet".to_string(),
                fire_at: Utc::now() + chrono::Duration::hours(1),
            })
            .await
            .expect("create");

        assert_eq!(tick_once(&st).await.expect("tick"), 0);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn timers_sweep_on_the_same_tick() {
        let db = test_db().await;
        let user = seed_user(&db, "alice@example.com").await;
        let hub = EventHub::new();
        let timers = TimerStore::new();
        let st = state(db, hub.clone(), timers.clone());

        let mut rx = hub.subscribe(user);
        // A timer already past its fire time.
        nagent_agents::agents::TimerSource::set(
            &st,
            user,
            "pasta",
            Utc::now() - chrono::Duration::seconds(5),
        )
        .await
        .expect("timer set");

        let dispatched = tick_once(&st).await.expect("tick");
        assert_eq!(dispatched, 1);
        match rx.try_recv().expect("timer event") {
            ServerEvent::TimerDue { message, .. } => assert_eq!(message, "pasta"),
            other => panic!("unexpected event: {other:?}"),
        }
        // The sweep removed the entry — no double-fire.
        assert!(timers.list_user(user).is_empty());
        assert_eq!(tick_once(&st).await.expect("tick 2"), 0);
    }
}
