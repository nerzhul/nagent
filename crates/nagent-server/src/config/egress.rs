//! `egress` — `[egress]` section: the outbound circuit breaker (AR1).
//!
//! When an external service fails N times consecutively (transport /
//! DNS error, 5xx), the shared [`nagent_support::egress`] circuit
//! breaker stops sending requests to that host for a cooldown period,
//! then admits one probe (half-open). The breaker is installed once
//! at boot (`app::build_app`) and picked up by every `EgressClient`
//! at construction.

use crate::config::file::TomlEgressConfig;
use crate::config::{ConfigError, env_opt, resolve_primitive};

#[derive(Debug, Clone)]
pub struct EgressConfig {
    /// Master switch for the per-host circuit breaker. When `false`,
    /// no breaker is installed and every `EgressClient` runs without
    /// one (the pre-AR1 behaviour).
    pub circuit_breaker_enabled: bool,
    /// Consecutive service failures (transport / DNS / 5xx) that trip
    /// the breaker open for one host.
    pub circuit_breaker_failure_threshold: u64,
    /// Cooldown before an open circuit admits a half-open probe.
    pub circuit_breaker_cooldown_secs: u64,
}

impl Default for EgressConfig {
    fn default() -> Self {
        Self {
            circuit_breaker_enabled: true,
            circuit_breaker_failure_threshold: 5,
            circuit_breaker_cooldown_secs: 30,
        }
    }
}

impl EgressConfig {
    pub fn from_env_with_toml(toml: Option<&TomlEgressConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            circuit_breaker_enabled: resolve_primitive(
                env_opt("EGRESS_CIRCUIT_BREAKER_ENABLED").as_deref(),
                toml.circuit_breaker_enabled,
                defaults.circuit_breaker_enabled,
                "EGRESS_CIRCUIT_BREAKER_ENABLED",
            )?,
            circuit_breaker_failure_threshold: resolve_primitive(
                env_opt("EGRESS_CIRCUIT_BREAKER_FAILURE_THRESHOLD").as_deref(),
                toml.circuit_breaker_failure_threshold,
                defaults.circuit_breaker_failure_threshold,
                "EGRESS_CIRCUIT_BREAKER_FAILURE_THRESHOLD",
            )?
            .max(1),
            circuit_breaker_cooldown_secs: resolve_primitive(
                env_opt("EGRESS_CIRCUIT_BREAKER_COOLDOWN_SECS").as_deref(),
                toml.circuit_breaker_cooldown_secs,
                defaults.circuit_breaker_cooldown_secs,
                "EGRESS_CIRCUIT_BREAKER_COOLDOWN_SECS",
            )?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_documented_contract() {
        let cfg = EgressConfig::default();
        assert!(cfg.circuit_breaker_enabled);
        assert_eq!(cfg.circuit_breaker_failure_threshold, 5);
        assert_eq!(cfg.circuit_breaker_cooldown_secs, 30);
    }

    #[test]
    fn toml_overrides_defaults() {
        let toml: TomlEgressConfig = toml::from_str(
            r#"
                circuit_breaker_enabled = false
                circuit_breaker_failure_threshold = 10
                circuit_breaker_cooldown_secs = 120
            "#,
        )
        .unwrap();
        let cfg = EgressConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert!(!cfg.circuit_breaker_enabled);
        assert_eq!(cfg.circuit_breaker_failure_threshold, 10);
        assert_eq!(cfg.circuit_breaker_cooldown_secs, 120);
    }

    #[test]
    fn failure_threshold_floors_at_one() {
        // A threshold of 0 would trip on the first failure — the
        // floor keeps "every request fails the circuit" impossible
        // by misconfiguration.
        let toml = TomlEgressConfig {
            circuit_breaker_failure_threshold: Some(0),
            ..Default::default()
        };
        let cfg = EgressConfig::from_env_with_toml(Some(&toml)).unwrap();
        assert_eq!(cfg.circuit_breaker_failure_threshold, 1);
    }
}
