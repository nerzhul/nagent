//! `blueprints` — `[blueprints]` section: per-user node-graph pipelines
//!
//! `enabled` is the master switch. When `false`, the
//! `/api/blueprints*` and `/api/tasks*` routes are not mounted and
//! `AppState.blueprints` is `None`. The config is always parsed (no
//! cargo feature gate on the env / TOML plumbing) so a build always
//! surfaces configuration mistakes at boot time.

use crate::config::file::TomlBlueprintsConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct BlueprintsConfig {
    /// Master switch for the `/api/blueprints*` + `/api/tasks*` routes.
    /// Defaults to `true` (the subsystem only exists when auth is on,
    /// since blueprints are per-user).
    pub enabled: bool,
    /// Per-blueprint node cap, enforced at save time.
    pub max_nodes: usize,
    /// Stored graph JSON cap (bytes).
    pub max_graph_bytes: usize,
    /// Per `llm.prompt` node template cap (bytes).
    pub max_template_bytes: usize,
    /// Per `input.text` node text cap (bytes).
    pub max_text_bytes: usize,
    /// Per-node output truncation (bytes).
    pub max_node_output_bytes: usize,
    /// Upper bound on nodes executed concurrently inside one dependency
    /// wave of a run. `1` restores the strictly sequential walk.
    pub max_parallel_nodes: usize,
    /// Stored run result cap (bytes).
    pub max_run_result_bytes: usize,
    /// Wall-clock cap per run (seconds).
    pub max_run_seconds: u64,
    /// Per-user concurrent run slots.
    pub max_concurrent_runs_per_user: usize,
    /// Run history rows kept per blueprint (oldest pruned).
    pub max_runs_per_blueprint: i64,
    /// Persisted events kept per run (the baseline migration); once the cap is hit, new events stop being persisted
    /// (the live SSE channel is unaffected).
    pub max_events_per_run: i64,
    /// Per-artifact body cap (bytes) in `run_artifacts` (same plan).
    pub max_artifact_bytes: usize,
    /// v2 allowlist of agents callable as `tool.<agent>` graph nodes.
    /// Exact names or `prefix_*`
    /// wildcards. Default: the read-only sandbox reads, `github_*`,
    /// and the `email_*` / `caldav_*` / `shortcut_*` integration
    /// agents the reference blueprints (e.g. `daily-digest`) are made
    /// of — the allowlist only controls which node types exist, not
    /// consent: gated calls still park per run and are decided by the
    /// user (`email_send` is pinned always-ask, never grantable).
    /// Machine-touching agents (`local_write_file`, `local_edit_file`,
    /// `local_exec`) and MCP tools stay operator opt-in. An entry
    /// that matches no registered agent is simply ignored.
    pub tool_agents: Vec<String>,
    /// Enable the automatic self-review pass after a successful run
    /// (HL7). When `true` and the run executed in a per-run worktree,
    /// a review pass (doc-sync check + the sandbox's `verify_command`)
    /// runs before the run row is finalized; findings are appended to
    /// the run result under `self_review`. The run itself is never
    /// blocked or failed by the review — it stays human-approved.
    /// Default: `false` (opt-in).
    pub self_review_enabled: bool,
}

impl Default for BlueprintsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_nodes: 64,
            max_graph_bytes: 256 * 1024,
            max_template_bytes: 16 * 1024,
            max_text_bytes: 64 * 1024,
            max_node_output_bytes: 256 * 1024,
            max_parallel_nodes: 4,
            max_run_result_bytes: 1024 * 1024,
            max_run_seconds: 300,
            max_concurrent_runs_per_user: 2,
            max_runs_per_blueprint: 50,
            max_events_per_run: 5000,
            max_artifact_bytes: 1024 * 1024,
            tool_agents: vec![
                "local_list_files".to_string(),
                "local_read_file".to_string(),
                "github_*".to_string(),
                "email_*".to_string(),
                "caldav_*".to_string(),
                "shortcut_*".to_string(),
            ],
            self_review_enabled: false,
        }
    }
}

impl BlueprintsConfig {
    pub fn from_env_with_toml(toml: Option<&TomlBlueprintsConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("BLUEPRINTS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "BLUEPRINTS_ENABLED",
            )?,
            max_nodes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_NODES").as_deref(),
                toml.max_nodes,
                defaults.max_nodes,
                "BLUEPRINTS_MAX_NODES",
            )?,
            max_graph_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_GRAPH_BYTES").as_deref(),
                toml.max_graph_bytes,
                defaults.max_graph_bytes,
                "BLUEPRINTS_MAX_GRAPH_BYTES",
            )?,
            max_template_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_TEMPLATE_BYTES").as_deref(),
                toml.max_template_bytes,
                defaults.max_template_bytes,
                "BLUEPRINTS_MAX_TEMPLATE_BYTES",
            )?,
            max_text_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_TEXT_BYTES").as_deref(),
                toml.max_text_bytes,
                defaults.max_text_bytes,
                "BLUEPRINTS_MAX_TEXT_BYTES",
            )?,
            max_node_output_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_NODE_OUTPUT_BYTES").as_deref(),
                toml.max_node_output_bytes,
                defaults.max_node_output_bytes,
                "BLUEPRINTS_MAX_NODE_OUTPUT_BYTES",
            )?,
            max_parallel_nodes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_PARALLEL_NODES").as_deref(),
                toml.max_parallel_nodes,
                defaults.max_parallel_nodes,
                "BLUEPRINTS_MAX_PARALLEL_NODES",
            )?,
            max_run_result_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_RUN_RESULT_BYTES").as_deref(),
                toml.max_run_result_bytes,
                defaults.max_run_result_bytes,
                "BLUEPRINTS_MAX_RUN_RESULT_BYTES",
            )?,
            max_run_seconds: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_RUN_SECONDS").as_deref(),
                toml.max_run_seconds,
                defaults.max_run_seconds,
                "BLUEPRINTS_MAX_RUN_SECONDS",
            )?,
            max_concurrent_runs_per_user: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_CONCURRENT_RUNS").as_deref(),
                toml.max_concurrent_runs_per_user,
                defaults.max_concurrent_runs_per_user,
                "BLUEPRINTS_MAX_CONCURRENT_RUNS",
            )?,
            max_runs_per_blueprint: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_RUNS_PER_BLUEPRINT").as_deref(),
                toml.max_runs_per_blueprint,
                defaults.max_runs_per_blueprint,
                "BLUEPRINTS_MAX_RUNS_PER_BLUEPRINT",
            )?,
            max_events_per_run: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_EVENTS_PER_RUN").as_deref(),
                toml.max_events_per_run,
                defaults.max_events_per_run,
                "BLUEPRINTS_MAX_EVENTS_PER_RUN",
            )?,
            max_artifact_bytes: resolve_primitive(
                env_opt("BLUEPRINTS_MAX_ARTIFACT_BYTES").as_deref(),
                toml.max_artifact_bytes,
                defaults.max_artifact_bytes,
                "BLUEPRINTS_MAX_ARTIFACT_BYTES",
            )?,
            // v2 `tool.*` allowlist — env (comma-separated) wins.
            tool_agents: match env_opt("BLUEPRINTS_TOOL_AGENTS") {
                Some(v) => v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect(),
                None => toml.tool_agents.unwrap_or(defaults.tool_agents),
            },
            self_review_enabled: resolve_primitive(
                env_opt("BLUEPRINTS_SELF_REVIEW_ENABLED").as_deref(),
                toml.self_review_enabled,
                defaults.self_review_enabled,
                "BLUEPRINTS_SELF_REVIEW_ENABLED",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tool_agents_cover_the_reference_blueprints() {
        // `daily-digest.json` needs github/email/caldav/shortcut
        // nodes to validate out of the box; machine-touching agents
        // stay operator opt-in.
        let allow = BlueprintsConfig::default().tool_agents;
        for prefix in ["github_*", "email_*", "caldav_*", "shortcut_*"] {
            assert!(
                allow.iter().any(|a| a == prefix),
                "missing `{prefix}` in {allow:?}"
            );
        }
        for opt_in in ["local_exec", "local_write_file", "local_edit_file"] {
            assert!(
                !allow.iter().any(|a| a == opt_in || a == "local_*"),
                "`{opt_in}` must stay operator opt-in: {allow:?}"
            );
        }
    }
}
