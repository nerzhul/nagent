//! Per-user blueprint pipelines + tasks
//!
//! - [`routes`]: `/api/blueprints*` (CRUD + node-type meta + run SSE + run history) and `/api/tasks*`, mounted on the auth-protected subtree where `/api/prompts` used to live.
//! - [`runtime`]: the server-side [`nagent_blueprints::Runtime`] impl — GitHub PR / Shortcut story input providers (vault credentials, same resolution as the dashboard endpoints), the LLM adapter (`provider/model` full id resolved through [`crate::llm::resolve::resolve_upstream`]) and the v2 `tool.<agent>` nodes (agent registry + confirmation ladder).
//! - [`approvals`]: the in-memory resolve channel for parked `tool.*` approvals.
//! - [`self_review`]: the HL7 automatic review pass over a run's
//!   worktree diff (doc-sync + sandbox verify command), appended to
//!   the run result before the run row is finalized.
//!
//! The engine itself lives in the pure `nagent-blueprints` crate.

pub mod approvals;
pub mod inputs;
pub mod routes;
pub mod runtime;
pub mod self_review;
pub mod templates;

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
    /// (`async_mode`) — the same
    /// interactive/background split the scheduler has, so a polling
    /// external agent cannot starve the browser's runs.
    pub bg_run_slots: Arc<tokio::sync::Semaphore>,
    pub engine: nagent_blueprints::Engine,
    /// Parked `tool.*` approvals waiting on the approve/deny endpoint.
    pub approvals: Arc<approvals::RunApprovalRegistry>,
    /// Dev-sandbox subsystem state — needed by
    /// `resolve_task_run` to resolve `tasks.sandbox_id` at run time.
    pub sandboxes: Option<crate::sandboxes::SandboxesState>,
    /// L2 daily brief: the shared server→browser
    /// push hub, so `deliver_chat_report` can broadcast a
    /// `schedule_report` event after posting a scheduled run's report
    /// into the chat session. `None` when `[reminders].enabled = false`
    /// (the WS transport lives in the reminders router) — the report is
    /// still persisted in the session history, the push is simply absent.
    pub hub: Option<Arc<crate::reminders::hub::EventHub>>,
    /// L2 daily brief: the instance's
    /// `[llm].default_model`, captured at build time. The shipped
    /// `daily-brief` template's digest node carries a model placeholder
    /// that install/list resolve to this — sourced from the config (not
    /// the runtime `LlmState`, which is `None` when `[llm].enabled =
    /// false`) so template materialization does not depend on the proxy
    /// being live. The installed row then holds a concrete model, the
    /// node's own LLM — editable/selectable in the blueprint editor and
    /// honoured as-is (full `provider/model` ids included) at run time.
    pub default_model: String,
    /// X13 outbound webhook dispatcher. `None` when
    /// `[outbound_webhooks].enabled = false` — the run lifecycle then
    /// skips the `run.finished` fan-out entirely. Built here (not on
    /// `AppState`) because `execute_run` — the only run-finished hook
    /// point — receives this state, and the dispatcher needs the auth
    /// DB + the vault key, both of which this builder already holds.
    pub outbound_webhooks: Option<Arc<crate::webhooks::outbound::OutboundDispatcher>>,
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
    hub: Option<Arc<crate::reminders::hub::EventHub>>,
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
    // the sandbox state is rebuilt here from the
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
        key: key.clone(),
        github_cfg: config.agents.github.clone(),
        shortcut_cfg: config.agents.shortcut.clone(),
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
    // X13: the outbound dispatcher rides the blueprints state — the
    // run lifecycle hook (`execute_run`) lives here, and the
    // dispatcher needs the auth DB + the vault key (HMAC secrets are
    // sealed with it), both already in hand at this point.
    let outbound_webhooks = if config.outbound_webhooks.enabled {
        Some(Arc::new(
            crate::webhooks::outbound::OutboundDispatcher::new(
                auth.store.clone(),
                config.outbound_webhooks.clone(),
                key.clone(),
            ),
        ))
    } else {
        None
    };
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
        hub,
        default_model: config.llm.default_model.clone(),
        outbound_webhooks,
    })
}
