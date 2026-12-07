//! `scheduler` — `[scheduler]` section: the boot supervisor that runs
//! per-user cron schedules over tasks (plan 1796658886857 Axis 3,
//! migration 0023).
//!
//! `enabled` is the master switch. When `false`, the `/api/schedules*`
//! and `/api/tasks/:name/schedule*` routes are not mounted,
//! `AppState.scheduler` is `None` and no supervisor task is spawned.
//! The config is always parsed (no cargo feature gate on the env /
//! TOML plumbing) so a build always surfaces configuration mistakes
//! at boot time. The scheduler also requires the blueprints subsystem
//! (`[blueprints].enabled` + auth + credentials key) — a schedule runs
//! a task, and tasks live there.

use crate::config::file::TomlSchedulerConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

/// Configuration for the scheduler subsystem.
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    /// Master switch for the `/api/schedules*` routes + supervisor.
    /// Defaults to `true` (the subsystem only exists when auth +
    /// blueprints are on, since schedules are per-user).
    pub enabled: bool,
    /// Supervisor tick period (seconds). The supervisor wakes up,
    /// selects due schedules (`next_run_at <= now`) and spawns their
    /// headless runs.
    pub tick_secs: u64,
    /// Minimum interval between two runs of one schedule (minutes).
    /// Enforced at schedule create/update by comparing the first two
    /// occurrences of the cron expression.
    pub min_interval_minutes: u64,
    /// Per-user schedule cap.
    pub max_schedules_per_user: i64,
    /// Per-user concurrent BACKGROUND run slots (separate from the
    /// interactive `run_slots` of the blueprints subsystem).
    pub background_run_slots: usize,
    /// Max schedules claimed per supervisor tick (bounds one tick's
    /// spawn burst).
    pub max_due_per_tick: i64,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_secs: 30,
            min_interval_minutes: 5,
            max_schedules_per_user: 20,
            background_run_slots: 1,
            max_due_per_tick: 10,
        }
    }
}

impl SchedulerConfig {
    pub fn from_env_with_toml(toml: Option<&TomlSchedulerConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("SCHEDULER_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "SCHEDULER_ENABLED",
            )?,
            tick_secs: resolve_primitive(
                env_opt("SCHEDULER_TICK_SECS").as_deref(),
                toml.tick_secs,
                defaults.tick_secs,
                "SCHEDULER_TICK_SECS",
            )?,
            min_interval_minutes: resolve_primitive(
                env_opt("SCHEDULER_MIN_INTERVAL_MINUTES").as_deref(),
                toml.min_interval_minutes,
                defaults.min_interval_minutes,
                "SCHEDULER_MIN_INTERVAL_MINUTES",
            )?,
            max_schedules_per_user: resolve_primitive(
                env_opt("SCHEDULER_MAX_PER_USER").as_deref(),
                toml.max_schedules_per_user,
                defaults.max_schedules_per_user,
                "SCHEDULER_MAX_PER_USER",
            )?,
            background_run_slots: resolve_primitive(
                env_opt("SCHEDULER_BACKGROUND_RUN_SLOTS").as_deref(),
                toml.background_run_slots,
                defaults.background_run_slots,
                "SCHEDULER_BACKGROUND_RUN_SLOTS",
            )?,
            max_due_per_tick: resolve_primitive(
                env_opt("SCHEDULER_MAX_DUE_PER_TICK").as_deref(),
                toml.max_due_per_tick,
                defaults.max_due_per_tick,
                "SCHEDULER_MAX_DUE_PER_TICK",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let cfg = SchedulerConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.tick_secs, 30);
        assert_eq!(cfg.min_interval_minutes, 5);
        assert_eq!(cfg.max_schedules_per_user, 20);
        assert_eq!(cfg.background_run_slots, 1);
        assert_eq!(cfg.max_due_per_tick, 10);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlSchedulerConfig {
            tick_secs: Some(10),
            ..Default::default()
        };
        let cfg = SchedulerConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.tick_secs, 10);
        assert_eq!(cfg.min_interval_minutes, 5);
    }
}
