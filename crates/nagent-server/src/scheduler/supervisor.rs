//! Boot supervisor for the scheduler subsystem (plan 1796658886857
//! Axis 3). One loop, started from `app::build_app`, ticks every
//! `[scheduler].tick_secs` seconds and claims due schedules from the
//! DB — the database is the source of truth, so restarts, schedule
//! edits and multi-process deployments need no in-memory sync.
//!
//! Claim semantics: `next_run_at` is advanced AT CLAIM TIME (before
//! the run starts), so a crash mid-run or a long queue never causes a
//! double execution, and there is deliberately no catch-up — a run
//! missed while the server was down is skipped, `next_run_at` simply
//! moves to the next future occurrence.

use std::time::Duration;

use chrono::Utc;
use uuid::Uuid;

use crate::blueprints::BlueprintsState;
use crate::blueprints::routes::{execute_run, resolve_task_run};
use crate::scheduler::SchedulerState;

#[derive(Debug, thiserror::Error)]
pub enum SchedulerError {
    #[error("database error: {0}")]
    Db(#[from] nagent_db::Error),
}

/// Supervisor loop. Never returns; spawned once at boot by
/// [`crate::scheduler::start_supervisor`].
pub async fn run_supervisor(state: SchedulerState) {
    let tick = Duration::from_secs(state.cfg.tick_secs.max(1));
    tracing::info!(
        tick_secs = state.cfg.tick_secs,
        "scheduler: supervisor started"
    );
    loop {
        tokio::time::sleep(tick).await;
        match tick_once(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(claimed = n, "scheduler: claimed due schedule(s)"),
            Err(e) => tracing::warn!(error = %e, "scheduler: tick failed"),
        }
    }
}

/// One supervisor pass: select due enabled schedules, claim each
/// (advance `next_run_at`), spawn its headless run. Returns the number
/// of schedules claimed. Exposed (not just the loop) so tests can drive
/// a single pass deterministically.
pub async fn tick_once(state: &SchedulerState) -> Result<usize, SchedulerError> {
    let now = Utc::now();
    let due = state
        .store
        .admin()
        .schedules
        .due(now, state.cfg.max_due_per_tick)
        .await?;
    let mut claimed = 0usize;
    for sched in due {
        let Ok(permit) = state.slots.clone().try_acquire_owned() else {
            tracing::warn!(
                schedule_id = %sched.id,
                "scheduler: background run slots exhausted, leaving schedule due"
            );
            continue;
        };
        let cron = match nagent_support::cron::parse(&sched.cron) {
            Ok(c) => c,
            Err(e) => {
                // A schedule that no longer parses must not spin the
                // tick forever: log and leave it due (it will be
                // visible as stuck); the owner can fix or delete it.
                tracing::warn!(schedule_id = %sched.id, error = %e, "scheduler: bad cron on schedule");
                continue;
            }
        };
        let Some(next) = cron.next_after(now) else {
            tracing::warn!(schedule_id = %sched.id, "scheduler: cron has no future occurrence");
            continue;
        };
        // Claim first: advance the due-cursor before spawning so a
        // crash mid-run cannot re-trigger this schedule on the next tick.
        state.store.admin().schedules.claim(sched.id, next).await?;
        claimed += 1;
        let store = state.store.clone();
        let bp = state.bp.clone();
        let schedule_id = sched.id;
        let user_id = sched.user_id;
        tokio::spawn(async move {
            run_scheduled(store, user_id, bp, schedule_id, permit).await;
        });
    }
    Ok(claimed)
}

/// Resolve the schedule's task, launch its headless run and record
/// the trigger on the schedule row (`last_run_*` = last time a run
/// was STARTED for this schedule; the run row itself carries the
/// outcome).
async fn run_scheduled(
    store: nagent_db::Db,
    user_id: Uuid,
    bp: BlueprintsState,
    schedule_id: Uuid,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let result = async {
        let sched = store
            .admin()
            .schedules
            .get_by_id(schedule_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "schedule deleted".to_string())?;
        let task = store
            .for_user(user_id)
            .tasks()
            .get_by_id(sched.task_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "task deleted".to_string())?;
        let run_id = launch_task_run(&store, user_id, &bp, &task, Some(schedule_id), permit)
            .await
            .map_err(|e| e.to_string())?;
        store
            .admin()
            .schedules
            .mark_finished(user_id, schedule_id, run_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<Uuid, String>(run_id)
    }
    .await;
    match result {
        Ok(run_id) => {
            tracing::info!(schedule_id = %schedule_id, run_id = %run_id, "scheduler: run started")
        }
        Err(e) => {
            tracing::warn!(schedule_id = %schedule_id, error = %e, "scheduler: run failed to start")
        }
    }
}

/// Shared launch path for the `run-now` route and the supervisor:
/// resolve the task (blueprint + graph + stored params), then start a
/// run with the given trigger. `permit` comes from the caller's
/// semaphore (background slots for the scheduler, interactive slots
/// for run-now? — no: run-now is a manual trigger but goes through
/// the background semaphore so it cannot bypass the headless budget;
/// see `routes::run_now_handler`).
pub(crate) async fn launch_task_run(
    store: &nagent_db::Db,
    user_id: Uuid,
    bp: &BlueprintsState,
    task: &nagent_db::TaskRow,
    schedule_id: Option<Uuid>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Uuid, crate::auth::error::AuthError> {
    // Headless runs have no chat session: only the task's own
    // `sandbox_id` applies (plan 1796759253278 precedence: task >
    // session > none).
    let resolved = resolve_task_run(store, user_id, bp, task, None).await?;
    let source = if schedule_id.is_some() {
        "schedule"
    } else {
        "manual"
    };
    let handle = execute_run(
        store,
        user_id,
        bp,
        &resolved.blueprint,
        resolved.graph,
        resolved.inputs,
        source,
        schedule_id,
        permit,
        resolved.sandbox,
    )
    .await?;
    Ok(handle.run_id)
}
