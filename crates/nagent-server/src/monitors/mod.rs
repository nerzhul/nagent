//! `monitors` — polling monitors over tasks (plan 1797490828000, P1-4
//! consolidated §2.6 item 2, migration 0047).
//!
//! A monitor is the change-based sibling of a [`crate::scheduler`]:
//! instead of a cron `next_run_at`, it carries a persisted `cursor` and
//! a fixed `interval_secs`. The [`supervisor`] ticks, claims due
//! monitors (advancing `next_check_at` at claim time so a crash never
//! re-triggers), polls GitHub through the existing [`nagent_github`]
//! client (L2 ETag cache — a `304` does not consume the primary rate
//! limit) and launches the bound task's headless run
//! (`blueprint_runs.source = 'poll'`) when the cursor advances. The
//! first check seeds the cursor without triggering.
//!
//! - [`routes`]: `GET/POST /api/monitors`, `PUT/DELETE /api/monitors/:id`,
//!   mounted on the auth-protected subtree next to the scheduler routes.
//! - [`supervisor`]: the boot supervisor.

pub mod routes;
pub mod supervisor;

use std::sync::Arc;

use crate::blueprints::BlueprintsState;
use crate::config::MonitorsConfig;
use crate::credentials::CredentialsKey;

/// Sub-state for the monitors subsystem. `None` on `AppState` when
/// `[monitors].enabled = false`, the blueprints subsystem is off, or
/// there is no credentials key (a monitor polls GitHub with the user's
/// vault token).
#[derive(Clone)]
pub struct MonitorsState {
    pub store: nagent_db::Db,
    pub cfg: MonitorsConfig,
    pub bp: BlueprintsState,
    /// Per-user concurrent BACKGROUND run slots — separate from the
    /// interactive `run_slots`, the scheduler's and the drain's.
    pub slots: Arc<tokio::sync::Semaphore>,
    pub github_cfg: nagent_github::GithubConfig,
    pub http: reqwest::Client,
    pub cred_key: Arc<CredentialsKey>,
}

impl std::fmt::Debug for MonitorsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorsState")
            .field("cfg", &self.cfg)
            .field("bp", &self.bp)
            .finish_non_exhaustive()
    }
}

/// Build the monitors state. Returns `None` when the subsystem is
/// disabled, blueprints are off, or there is no credentials key.
pub fn build_monitors_state(
    cfg: &MonitorsConfig,
    bp: Option<BlueprintsState>,
    store: nagent_db::Db,
    cred_key: Option<Arc<CredentialsKey>>,
    github_cfg: nagent_github::GithubConfig,
) -> Option<MonitorsState> {
    if !cfg.enabled {
        return None;
    }
    let bp = bp?;
    let cred_key = cred_key?;
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .ok()?;
    Some(MonitorsState {
        store,
        cfg: cfg.clone(),
        bp,
        slots: Arc::new(tokio::sync::Semaphore::new(cfg.run_slots.max(1))),
        github_cfg,
        http,
        cred_key,
    })
}

/// Spawn the boot supervisor loop. Called once from `app::build_app`;
/// the loop never returns.
pub fn start_supervisor(state: MonitorsState) {
    tokio::spawn(supervisor::run_supervisor(state));
}
