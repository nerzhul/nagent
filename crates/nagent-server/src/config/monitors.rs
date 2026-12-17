//! `monitors` — `[monitors]` section: the boot supervisor that polls
//! GitHub for changes and runs per-user tasks when the cursor advances
//! (plan 1797490828000, P1-4 consolidated §2.6 item 2, migration 0047).
//!
//! `enabled` is the master switch. When `false`, the `/api/monitors*`
//! routes are not mounted, `AppState.monitors` is `None` and no
//! supervisor task is spawned. The config is always parsed (no cargo
//! feature gate on the env / TOML plumbing) so a build always surfaces
//! configuration mistakes at boot time. The subsystem also requires the
//! blueprints subsystem (`[blueprints].enabled` + auth) — a monitor runs
//! a task, and tasks live there.

use crate::config::file::TomlMonitorsConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct MonitorsConfig {
    /// Master switch for the `/api/monitors*` routes + supervisor.
    /// Defaults to `true` (the subsystem only exists when auth +
    /// blueprints are on, since monitors are per-user).
    pub enabled: bool,
    /// Supervisor tick period (seconds).
    pub tick_secs: u64,
    /// Minimum interval between two polls of one monitor (seconds),
    /// enforced at monitor create/update.
    pub min_interval_secs: i64,
    /// Per-user monitor cap.
    pub max_per_user: i64,
    /// Max monitors claimed per supervisor tick.
    pub max_due_per_tick: i64,
    /// Per-user concurrent BACKGROUND run slots (separate from the
    /// interactive `run_slots`, the scheduler's and the drain's).
    pub run_slots: usize,
}

impl Default for MonitorsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_secs: 30,
            min_interval_secs: 60,
            max_per_user: 10,
            max_due_per_tick: 5,
            run_slots: 1,
        }
    }
}

impl MonitorsConfig {
    pub fn from_env_with_toml(toml: Option<&TomlMonitorsConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("MONITORS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "MONITORS_ENABLED",
            )?,
            tick_secs: resolve_primitive(
                env_opt("MONITORS_TICK_SECS").as_deref(),
                toml.tick_secs,
                defaults.tick_secs,
                "MONITORS_TICK_SECS",
            )?,
            min_interval_secs: resolve_primitive(
                env_opt("MONITORS_MIN_INTERVAL_SECS").as_deref(),
                toml.min_interval_secs,
                defaults.min_interval_secs,
                "MONITORS_MIN_INTERVAL_SECS",
            )?,
            max_per_user: resolve_primitive(
                env_opt("MONITORS_MAX_PER_USER").as_deref(),
                toml.max_per_user,
                defaults.max_per_user,
                "MONITORS_MAX_PER_USER",
            )?,
            max_due_per_tick: resolve_primitive(
                env_opt("MONITORS_MAX_DUE_PER_TICK").as_deref(),
                toml.max_due_per_tick,
                defaults.max_due_per_tick,
                "MONITORS_MAX_DUE_PER_TICK",
            )?,
            run_slots: resolve_primitive(
                env_opt("MONITORS_RUN_SLOTS").as_deref(),
                toml.run_slots,
                defaults.run_slots,
                "MONITORS_RUN_SLOTS",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let cfg = MonitorsConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.tick_secs, 30);
        assert_eq!(cfg.min_interval_secs, 60);
        assert_eq!(cfg.max_per_user, 10);
        assert_eq!(cfg.max_due_per_tick, 5);
        assert_eq!(cfg.run_slots, 1);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlMonitorsConfig {
            tick_secs: Some(10),
            ..Default::default()
        };
        let cfg = MonitorsConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.tick_secs, 10);
        assert_eq!(cfg.min_interval_secs, 60);
    }
}
