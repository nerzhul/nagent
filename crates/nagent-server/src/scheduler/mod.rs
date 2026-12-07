//! `scheduler` — cron schedules over tasks (plan 1796658886857 Axis 3,
//! migration 0023).
//!
//! A schedule binds one 5-field cron expression to ONE task
//! (`UNIQUE(user_id, task_id)`), never to a bare blueprint: the task
//! carries the stored `params`, so a scheduled run executes exactly
//! what the task's Run button runs (shared [`resolve_task_run`]).
//!
//! - [`routes`]: `GET /api/schedules`, `GET/PUT/DELETE
//!   /api/tasks/:name/schedule`, `POST /api/tasks/:name/schedule/run-now`,
//!   mounted on the auth-protected subtree next to the blueprints routes.
//! - [`supervisor`]: the boot supervisor — one loop that ticks every
//!   `[scheduler].tick_secs`, claims due schedules (`next_run_at <= now`,
//!   advancing `next_run_at` at claim time so a crash mid-run never
//!   re-triggers) and spawns headless runs through
//!   [`crate::blueprints::routes::execute_run`] with `source =
//!   "schedule"`. No catch-up: a missed run is skipped by construction.

pub mod routes;
pub mod supervisor;

use std::sync::Arc;

use crate::blueprints::BlueprintsState;
use crate::config::SchedulerConfig;

/// Sub-state for the scheduler subsystem. `None` on `AppState` when
/// `[scheduler].enabled = false` or the blueprints subsystem is off
/// (schedules run tasks, and tasks need the blueprints runtime).
#[derive(Clone)]
pub struct SchedulerState {
    pub store: nagent_db::Db,
    pub cfg: SchedulerConfig,
    pub bp: BlueprintsState,
    /// Per-user concurrent BACKGROUND run slots — deliberately separate
    /// from the blueprints' interactive `run_slots` so a scheduled run
    /// never starves (or is starved by) a browser run.
    pub slots: Arc<tokio::sync::Semaphore>,
}

impl std::fmt::Debug for SchedulerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulerState")
            .field("cfg", &self.cfg)
            .field("bp", &self.bp)
            .finish_non_exhaustive()
    }
}

/// Build the scheduler state. Returns `None` when the scheduler is
/// disabled or blueprints are off (no auth backend → no tasks →
/// nothing to schedule).
pub fn build_scheduler_state(
    cfg: &SchedulerConfig,
    bp: Option<BlueprintsState>,
    store: nagent_db::Db,
) -> Option<SchedulerState> {
    if !cfg.enabled {
        return None;
    }
    let bp = bp?;
    Some(SchedulerState {
        store,
        cfg: cfg.clone(),
        bp,
        slots: Arc::new(tokio::sync::Semaphore::new(cfg.background_run_slots.max(1))),
    })
}

/// Spawn the boot supervisor loop. Called once from `app::build_app`
/// (same pattern as the documents purge job); the loop never returns.
pub fn start_supervisor(state: SchedulerState) {
    tokio::spawn(supervisor::run_supervisor(state));
}
