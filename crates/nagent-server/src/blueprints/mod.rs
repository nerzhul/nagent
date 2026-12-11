//! Per-user blueprint pipelines + tasks
//!
//! - [`routes`]: `/api/blueprints*` (CRUD + node-type meta + run SSE + run history) and `/api/tasks*`, mounted on the auth-protected subtree where `/api/prompts` used to live.
//! - [`runtime`]: the server-side [`nagent_blueprints::Runtime`] impl — GitHub PR / Shortcut story input providers (vault credentials, same resolution as the dashboard endpoints), the LLM adapter (`provider/model` full id resolved through [`crate::llm::resolve::resolve_upstream`]) and the v2 `tool.<agent>` nodes (agent registry + confirmation ladder, plan 1796658886857 §4.2 P1-2).
//! - [`approvals`]: the in-memory resolve channel for parked `tool.*` approvals.
//!
//! The engine itself lives in the pure `nagent-blueprints` crate.

pub mod approvals;
pub mod routes;
pub mod runtime;

use std::sync::Arc;

use crate::config::BlueprintsConfig;
use crate::state::{AuthState, LlmState};

/// Sub-state for the blueprint subsystem. `None` on `AppState` when
/// `[blueprints].enabled = false` (or no auth backend — blueprints
/// are per-user, so there is no vault to read from without auth).
#[derive(Clone)]
pub struct BlueprintsState {
    pub store: nagent_db::Db,
    pub cfg: BlueprintsConfig,
    pub runtime: Arc<runtime::ServerRuntime>,
    /// Per-user concurrent run slots (interactive SSE runs).
    pub run_slots: Arc<tokio::sync::Semaphore>,
    /// Background slots for non-interactive async runs
    /// (`async_mode`, plan 1797854400000 phase 2) — the same
    /// interactive/background split the scheduler has, so a polling
    /// external agent cannot starve the browser's runs.
    pub bg_run_slots: Arc<tokio::sync::Semaphore>,
    pub engine: nagent_blueprints::Engine,
    /// Parked `tool.*` approvals waiting on the approve/deny endpoint.
    pub approvals: Arc<approvals::RunApprovalRegistry>,
    /// Dev-sandbox subsystem state (plan 1796759253278) — needed by
    /// `resolve_task_run` to resolve `tasks.sandbox_id` at run time.
    pub sandboxes: Option<crate::sandboxes::SandboxesState>,
}

impl std::fmt::Debug for BlueprintsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlueprintsState")
            .field("cfg", &self.cfg)
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

/// Build the state from the app's existing pieces. Returns `None`
/// when blueprints are disabled or there is no auth backend.
pub fn build_blueprints_state(
    cfg: &BlueprintsConfig,
    llm: Option<&LlmState>,
    auth: Option<&AuthState>,
    config: &crate::config::Config,
    credential_key: Option<Arc<crate::credentials::CredentialsKey>>,
    agents: Option<crate::agents::AgentRegistry>,
) -> Option<BlueprintsState> {
    if !cfg.enabled {
        return None;
    }
    let auth = auth?;
    // No credentials key → no vault → the input providers could never
    // resolve a token, so the whole subsystem stays off (same guard
    // as the dashboard routers).
    let key = credential_key?;
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .build()
        .ok()?;
    let approvals = Arc::new(approvals::RunApprovalRegistry::new());
    // Plan 1796759253278: the sandbox state is rebuilt here from the
    // same config + auth DB the app-level state uses (identical inputs
    // → identical state); task runs resolve `tasks.sandbox_id` through
    // it.
    let sandboxes = crate::sandboxes::build_sandboxes_state(
        &config.sandboxes,
        auth.store.clone(),
        Some(key.clone()),
        &config.agents.github,
    );
    let runtime = Arc::new(runtime::ServerRuntime {
        store: auth.store.clone(),
        key,
        github_cfg: config.agents.github.clone().into(),
        shortcut_cfg: config.agents.shortcut.clone().into(),
        http,
        llm: llm.cloned(),
        auth: Some(auth.clone()),
        agents: agents.unwrap_or_default(),
        services: auth.services.clone(),
        resolver: auth.credential_resolver.clone(),
        approvals: approvals.clone(),
        tool_agents: cfg.tool_agents.clone(),
        sandboxes: sandboxes.clone(),
    });
    let engine = nagent_blueprints::Engine::new(nagent_blueprints::EngineLimits {
        validation: nagent_blueprints::ValidationLimits {
            max_nodes: cfg.max_nodes,
            max_template_bytes: cfg.max_template_bytes,
            max_text_bytes: cfg.max_text_bytes,
        },
        max_node_output_bytes: cfg.max_node_output_bytes,
        max_parallel_nodes: cfg.max_parallel_nodes,
    });
    Some(BlueprintsState {
        store: auth.store.clone(),
        cfg: cfg.clone(),
        runtime,
        run_slots: Arc::new(tokio::sync::Semaphore::new(
            cfg.max_concurrent_runs_per_user.max(1),
        )),
        bg_run_slots: Arc::new(tokio::sync::Semaphore::new(
            cfg.max_concurrent_runs_per_user.max(1),
        )),
        engine,
        approvals,
        sandboxes,
    })
}
