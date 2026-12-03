//! Per-user blueprint pipelines + tasks (plan 1796228370881,
//! migrations 0020/0021).
//!
//! - [`routes`]: `/api/blueprints*` (CRUD + node-type meta + run SSE + run history) and `/api/tasks*`, mounted on the auth-protected subtree where `/api/prompts` used to live.
//! - [`runtime`]: the server-side [`nagent_blueprints::Runtime`] impl — GitHub PR / Shortcut story input providers (vault credentials, same resolution as the dashboard endpoints) and the LLM adapter (`provider/model` full id resolved through [`crate::llm::resolve::resolve_upstream`]).
//!
//! The engine itself lives in the pure `nagent-blueprints` crate.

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
    /// Per-user concurrent run slots.
    pub run_slots: Arc<tokio::sync::Semaphore>,
    pub engine: nagent_blueprints::Engine,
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
    let runtime = Arc::new(runtime::ServerRuntime {
        store: auth.store.clone(),
        key,
        github_cfg: config.agents.github.clone().into(),
        shortcut_cfg: config.agents.shortcut.clone().into(),
        http,
        llm: llm.cloned(),
        auth: Some(auth.clone()),
    });
    let engine = nagent_blueprints::Engine::new(nagent_blueprints::EngineLimits {
        validation: nagent_blueprints::ValidationLimits {
            max_nodes: cfg.max_nodes,
            max_template_bytes: cfg.max_template_bytes,
            max_text_bytes: cfg.max_text_bytes,
        },
        max_node_output_bytes: cfg.max_node_output_bytes,
    });
    Some(BlueprintsState {
        store: auth.store.clone(),
        cfg: cfg.clone(),
        runtime,
        run_slots: Arc::new(tokio::sync::Semaphore::new(
            cfg.max_concurrent_runs_per_user.max(1),
        )),
        engine,
    })
}
