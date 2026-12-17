//! Boot supervisor for the webhook→runs drain (plan 1797490828000,
//! P1-4 consolidated §2.6 item 1, migration 0046).
//!
//! One loop, started from `app::build_app`, ticks every
//! `[webhooks].drain_tick_secs` seconds and drains the `pending`
//! `webhook_events` queue into headless runs — the database is the
//! source of truth, so restarts need no in-memory sync and a delivery
//! accepted with `202` is never lost.
//!
//! Claim semantics mirror the scheduler's: a row is claimed
//! (`pending` → `processing`, atomically) BEFORE the run is spawned, so
//! a crash mid-run never re-triggers the event. A `processing` row left
//! behind by a crash is failed closed (`drain crashed`) by the stale
//! sweep rather than re-run — at-least-once duplicate runs are worse
//! than a lost one. A `pending` row older than
//! `[webhooks].drain_max_age_hours` is failed (`stale event`): every
//! drained event is one LLM run, so a day-old backlog must not trickle
//! into the model.
//!
//! Each event is matched to a binding (`find_match`, wildcard-aware),
//! the binding's task resolved, and [`launch_webhook_run`] starts the
//! run with `source = "webhook"`. Slots exhausted → the row stays
//! `pending` (backpressure, retried next tick). No binding / no owner →
//! `ignored` (not an error).

use std::sync::Arc;

use crate::blueprints::BlueprintsState;
use crate::blueprints::routes::{launch_webhook_run, record_audit};
use crate::config::WebhooksConfig;

#[derive(Debug, thiserror::Error)]
pub enum DrainError {
    #[error("database error: {0}")]
    Db(#[from] nagent_db::Error),
}

/// Sub-state for the webhook drain. `None` on `AppState` when
/// `[webhooks].drain_enabled = false` or the blueprints subsystem is off
/// (a binding runs a task, and tasks need the blueprints runtime).
#[derive(Clone)]
pub struct DrainState {
    pub store: nagent_db::Db,
    pub cfg: WebhooksConfig,
    pub bp: BlueprintsState,
    /// Concurrent drain run slots — deliberately separate from the
    /// interactive `run_slots`, the scheduler's background slots and the
    /// monitors', so a webhook burst never starves (or is starved by)
    /// them.
    pub slots: Arc<tokio::sync::Semaphore>,
}

impl std::fmt::Debug for DrainState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrainState")
            .field("cfg", &self.cfg)
            .field("bp", &self.bp)
            .finish_non_exhaustive()
    }
}

/// Build the drain state. Returns `None` when the receiver is disabled
/// (`[webhooks].enabled = false` — no deliveries are accepted, so there
/// is nothing to drain), when the drain itself is off
/// (`[webhooks].drain_enabled = false`), or when blueprints are off.
pub fn build_drain_state(
    cfg: &WebhooksConfig,
    bp: Option<BlueprintsState>,
    store: nagent_db::Db,
) -> Option<DrainState> {
    if !cfg.enabled || !cfg.drain_enabled {
        return None;
    }
    let bp = bp?;
    Some(DrainState {
        store,
        cfg: cfg.clone(),
        bp,
        slots: Arc::new(tokio::sync::Semaphore::new(cfg.drain_run_slots.max(1))),
    })
}

/// Spawn the boot supervisor loop. Called once from `app::build_app`;
/// the loop never returns.
pub fn start_drain_supervisor(state: DrainState) {
    tokio::spawn(run_supervisor(state));
}

/// Supervisor loop. Never returns.
pub async fn run_supervisor(state: DrainState) {
    let tick = std::time::Duration::from_secs(state.cfg.drain_tick_secs.max(1));
    tracing::info!(
        tick_secs = state.cfg.drain_tick_secs,
        "webhooks: drain supervisor started"
    );
    loop {
        tokio::time::sleep(tick).await;
        match tick_once(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(drained = n, "webhooks: drain claimed event(s)"),
            Err(e) => tracing::warn!(error = %e, "webhooks: drain tick failed"),
        }
    }
}

/// One drain pass: sweep stale/old rows, then claim + launch up to
/// `drain_batch` pending events. Returns the number of events launched.
/// Exposed (not just the loop) so tests can drive a single pass
/// deterministically.
pub async fn tick_once(state: &DrainState) -> Result<usize, DrainError> {
    // Fail-closed crash recovery + cost guard, before claiming new work.
    state
        .store
        .admin()
        .webhook_events
        .sweep_stale_processing(state.cfg.drain_stale_secs)
        .await?;
    state
        .store
        .admin()
        .webhook_events
        .sweep_old_pending(state.cfg.drain_max_age_hours)
        .await?;

    let pending = state
        .store
        .admin()
        .webhook_events
        .pending(state.cfg.drain_batch)
        .await?;
    let mut launched = 0usize;
    for event in pending {
        if drain_event(state, &event).await? {
            launched += 1;
        }
    }
    Ok(launched)
}

/// Drain one event. Returns `Ok(true)` when a run was launched. An
/// event with no owner / no binding is `ignored` (not an error); a
/// deleted task or a launch failure is `failed`.
async fn drain_event(
    state: &DrainState,
    event: &nagent_db::WebhookEventRow,
) -> Result<bool, DrainError> {
    let store = state.store.clone();
    let Some(user_id) = event.user_id else {
        // No resolved owner (unknown repo, or the user was deleted):
        // nothing to run as.
        store.admin().webhook_events.mark_ignored(event.id).await?;
        return Ok(false);
    };
    let (Some(repo), Some(ev_name)) = (event.repo.as_deref(), event.event.as_deref()) else {
        store.admin().webhook_events.mark_ignored(event.id).await?;
        return Ok(false);
    };

    let binding = store
        .admin()
        .webhook_bindings
        .find_match(user_id, &event.source, repo, ev_name)
        .await?;
    let Some(binding) = binding else {
        store.admin().webhook_events.mark_ignored(event.id).await?;
        record_audit(&store, user_id, "webhook_no_binding");
        return Ok(false);
    };

    let task = store
        .for_user(user_id)
        .tasks()
        .get_by_id(binding.task_id)
        .await
        .map_err(DrainError::Db)?;
    let Some(task) = task else {
        let err = "bound task no longer exists".to_string();
        store
            .admin()
            .webhook_events
            .mark_failed(event.id, &err)
            .await?;
        record_audit(&store, user_id, "webhook_drain_failed");
        return Ok(false);
    };

    // Backpressure: no free slot → leave the row pending for the next
    // tick (the scheduler's "leaving schedule due" pattern).
    let Ok(permit) = state.slots.clone().try_acquire_owned() else {
        tracing::debug!(event_id = %event.id, "webhooks: drain slots exhausted, leaving event pending");
        return Ok(false);
    };

    // Claim atomically (pending → processing) only once we are committed
    // to launching, so a slot-starved event is never stuck `processing`.
    if !state.store.admin().webhook_events.claim(event.id).await? {
        drop(permit);
        return Ok(false);
    }

    let st = state.store.clone();
    let bp = state.bp.clone();
    let event_id = event.id;
    let ev = event.clone();
    let task_id = task.id;
    tokio::spawn(async move {
        let result: Result<uuid::Uuid, String> = async {
            let task_row = st
                .for_user(user_id)
                .tasks()
                .get_by_id(task_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "task deleted before launch".to_string())?;
            let handle = launch_webhook_run(&st, user_id, &bp, &task_row, &ev, permit)
                .await
                .map_err(|e| e.to_string())?;
            Ok(handle.run_id)
        }
        .await;
        match result {
            Ok(run_id) => {
                if let Err(e) = st
                    .admin()
                    .webhook_events
                    .mark_processed(event_id, run_id)
                    .await
                {
                    tracing::warn!(event_id = %event_id, error = %e, "webhooks: mark_processed failed");
                }
                tracing::info!(event_id = %event_id, run_id = %run_id, "webhooks: drain launched run");
                record_audit(&st, user_id, "webhook_drain_ok");
            }
            Err(msg) => {
                let _ = st.admin().webhook_events.mark_failed(event_id, &msg).await;
                tracing::warn!(event_id = %event_id, error = %msg, "webhooks: drain run failed to start");
                record_audit(&st, user_id, "webhook_drain_failed");
            }
        }
    });
    Ok(true)
}
