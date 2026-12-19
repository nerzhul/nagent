//! `specs` — `[specs]` section: the spec-first loop lifecycle (plan
//! 1797495944528, HL6 / P1-6 consolidated §2.7, migration 0009).
//!
//! The subsystem stores the stage machine + gate decisions in the DB;
//! the spec documents themselves live in the chat sessions' worktrees
//! (`.nagent/specs/<id>.md`). It requires `[auth]` (the rows are
//! per-user) and the sandboxes subsystem (the documents live in
//! session worktrees); `spec_write` fails closed when either is off.

use crate::config::file::TomlSpecsConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct SpecsConfig {
    /// Master switch for the `/api/specs*` routes + the `spec_write`
    /// chat tool source. Defaults to `true`.
    pub enabled: bool,
    /// Hard cap on one section body written by `spec_write` (bytes).
    pub max_body_bytes: usize,
    /// Per-user spec cap.
    pub max_specs_per_user: i64,
}

impl Default for SpecsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_body_bytes: 64 * 1024,
            max_specs_per_user: 50,
        }
    }
}

impl SpecsConfig {
    pub fn from_env_with_toml(toml: Option<&TomlSpecsConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("SPECS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "SPECS_ENABLED",
            )?,
            max_body_bytes: resolve_primitive(
                env_opt("SPECS_MAX_BODY_BYTES").as_deref(),
                toml.max_body_bytes,
                defaults.max_body_bytes,
                "SPECS_MAX_BODY_BYTES",
            )?,
            max_specs_per_user: resolve_primitive(
                env_opt("SPECS_MAX_SPECS_PER_USER").as_deref(),
                toml.max_specs_per_user,
                defaults.max_specs_per_user,
                "SPECS_MAX_SPECS_PER_USER",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let cfg = SpecsConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_body_bytes, 64 * 1024);
        assert_eq!(cfg.max_specs_per_user, 50);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlSpecsConfig {
            max_specs_per_user: Some(5),
            ..Default::default()
        };
        let cfg = SpecsConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.max_specs_per_user, 5);
        assert!(cfg.enabled);
        assert_eq!(cfg.max_body_bytes, 64 * 1024);
    }
}
