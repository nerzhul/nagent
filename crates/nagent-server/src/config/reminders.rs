//! `reminders` — `[reminders]` section: the L1 reminders + timers +
//! activity-center subsystem (consolidated plan §3.1).
//!
//! `enabled` is the master switch. When `false`, the `/api/reminders*`
//! and `/api/timers*` routes are not mounted, the `/api/events`
//! WebSocket is not mounted, `AppState.reminders` is `None`, no
//! supervisor task is spawned, and the `reminder_*` / `timer_*` agents
//! fail closed (their sources are simply not wired into the tool-loop
//! `UserContext`). The config is always parsed (no cargo feature gate
//! on the env / TOML plumbing) so a build always surfaces
//! configuration mistakes at boot time. Like the scheduler, the
//! subsystem requires the auth DB (reminders are per-user rows).

use crate::config::file::TomlRemindersConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct RemindersConfig {
    /// Master switch for the routes + supervisor + agent wiring.
    /// Defaults to `true` (the subsystem only exists when the auth DB
    /// is reachable, since reminders are per-user rows).
    pub enabled: bool,
    /// Supervisor tick period (seconds). The supervisor wakes up,
    /// claims due reminders (`fire_at <= now`, `status = 'pending'`)
    /// and sweeps the in-memory timers through the same loop.
    pub tick_secs: u64,
    /// Max reminders claimed (and dispatched) per supervisor tick —
    /// bounds one tick's work after a long downtime.
    pub max_due_per_tick: i64,
    /// Per-user cap on PENDING reminders. The rails against a runaway
    /// model (or a prompt-injected one) spamming `reminder_set`: each
    /// reminder fires once and disappears, so the live set stays small
    /// in practice; the cap only guards the pathological case.
    pub max_pending_per_user: i64,
    /// Per-user cap on live in-memory timers (same rails posture as
    /// `max_pending_per_user`).
    pub max_timers_per_user: i64,
}

impl Default for RemindersConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick_secs: 30,
            max_due_per_tick: 20,
            max_pending_per_user: 20,
            max_timers_per_user: 20,
        }
    }
}

impl RemindersConfig {
    pub fn from_env_with_toml(toml: Option<&TomlRemindersConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("REMINDERS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "REMINDERS_ENABLED",
            )?,
            tick_secs: resolve_primitive(
                env_opt("REMINDERS_TICK_SECS").as_deref(),
                toml.tick_secs,
                defaults.tick_secs,
                "REMINDERS_TICK_SECS",
            )?,
            max_due_per_tick: resolve_primitive(
                env_opt("REMINDERS_MAX_DUE_PER_TICK").as_deref(),
                toml.max_due_per_tick,
                defaults.max_due_per_tick,
                "REMINDERS_MAX_DUE_PER_TICK",
            )?,
            max_pending_per_user: resolve_primitive(
                env_opt("REMINDERS_MAX_PENDING_PER_USER").as_deref(),
                toml.max_pending_per_user,
                defaults.max_pending_per_user,
                "REMINDERS_MAX_PENDING_PER_USER",
            )?,
            max_timers_per_user: resolve_primitive(
                env_opt("REMINDERS_MAX_TIMERS_PER_USER").as_deref(),
                toml.max_timers_per_user,
                defaults.max_timers_per_user,
                "REMINDERS_MAX_TIMERS_PER_USER",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let cfg = RemindersConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.tick_secs, 30);
        assert_eq!(cfg.max_due_per_tick, 20);
        assert_eq!(cfg.max_pending_per_user, 20);
        assert_eq!(cfg.max_timers_per_user, 20);
    }

    #[test]
    fn toml_overlay_fills_unset_knobs() {
        let toml = TomlRemindersConfig {
            tick_secs: Some(10),
            ..Default::default()
        };
        let cfg = RemindersConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.tick_secs, 10);
        assert_eq!(cfg.max_pending_per_user, 20);
    }
}
