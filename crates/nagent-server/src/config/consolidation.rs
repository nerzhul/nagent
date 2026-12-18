//! `consolidation` — `[consolidation]` section: the PM3 memory
//! consolidation job.
//!
//! The job is a background supervisor (same shape as the documents
//! purge / reminders loops): every `interval_hours` it walks the users
//! and, per user, (1) decays the confidence of memories that have not
//! been recalled recently so stale facts sink in the recall ranking,
//! and (2) with `llm_adjudication` on, groups the memories by subject
//! and asks the instance LLM to merge duplicates and resolve
//! contradictions — applied fail-closed (a malformed LLM reply skips
//! the group, never a partial write).
//!
//! Privacy boundary: the adjudication step decrypts memory values and
//! sends them to the configured LLM provider — the same egress the
//! chat recall path already performs, but from a background job with
//! no active chat. The job is therefore **opt-in** (`enabled = false`
//! by default) and the LLM step has its own switch (`llm_adjudication`):
//! off = decay only, no memory content leaves the process. Both the
//! job and the adjudication also honor the `[llm].allow_user_memory`
//! kill switch — memory off means no consolidation.
//!
//! `enabled` is the master switch: when `false` (or the credentials
//! key / memory source are unavailable) no supervisor task is spawned.
//! The config is always parsed so a build surfaces configuration
//! mistakes at boot time.
//!
//! The PM3 "reflects over PM2 session digests" piece is deferred
//! (backlog P2-9): session digests exist since PM2 landed, but the
//! reflection / adjudication pass over them is not yet implemented.

use crate::config::file::TomlConsolidationConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct ConsolidationConfig {
    /// Master switch for the consolidation supervisor. Defaults to
    /// `false`: the job decrypts memories and (with adjudication on)
    /// sends their content to the LLM, so the operator opts in
    /// deliberately.
    pub enabled: bool,
    /// Hours between two consolidation passes (per pass: decay +
    /// adjudication over every user's memories).
    pub interval_hours: u64,
    /// Run the LLM dedup / contradiction-adjudication step. When
    /// `false` the job only decays confidence — no memory content
    /// leaves the process. Defaults to `true` (the job itself is
    /// opt-in via `enabled`).
    pub llm_adjudication: bool,
    /// Cap on the memories scanned per user per pass (bounds one
    /// pass's decrypt + LLM work). Oldest memories first; the rest
    /// wait for the next pass.
    pub max_memories_per_user: usize,
}

impl Default for ConsolidationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_hours: 24,
            llm_adjudication: true,
            max_memories_per_user: 200,
        }
    }
}

impl ConsolidationConfig {
    pub fn from_env_with_toml(toml: Option<&TomlConsolidationConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("CONSOLIDATION_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "CONSOLIDATION_ENABLED",
            )?,
            interval_hours: resolve_primitive(
                env_opt("CONSOLIDATION_INTERVAL_HOURS").as_deref(),
                toml.interval_hours,
                defaults.interval_hours,
                "CONSOLIDATION_INTERVAL_HOURS",
            )?,
            llm_adjudication: resolve_primitive(
                env_opt("CONSOLIDATION_LLM_ADJUDICATION").as_deref(),
                toml.llm_adjudication,
                defaults.llm_adjudication,
                "CONSOLIDATION_LLM_ADJUDICATION",
            )?,
            max_memories_per_user: resolve_primitive(
                env_opt("CONSOLIDATION_MAX_MEMORIES_PER_USER").as_deref(),
                toml.max_memories_per_user,
                defaults.max_memories_per_user,
                "CONSOLIDATION_MAX_MEMORIES_PER_USER",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_opt_in() {
        let d = ConsolidationConfig::default();
        assert!(!d.enabled, "the job must be opt-in (memory egress)");
        assert_eq!(d.interval_hours, 24);
        assert!(d.llm_adjudication);
        assert_eq!(d.max_memories_per_user, 200);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlConsolidationConfig {
            enabled: Some(true),
            interval_hours: Some(6),
            llm_adjudication: Some(false),
            max_memories_per_user: None,
        };
        let c = ConsolidationConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert!(c.enabled);
        assert_eq!(c.interval_hours, 6);
        assert!(!c.llm_adjudication);
        assert_eq!(c.max_memories_per_user, 200);
    }
}
