//! Shared [`EgressConfig`] builder for the single-host REST agents.

use crate::EgressConfig;

/// Pin the egress config to one host: the hostname allow-list keeps the
/// SSRF pre-flight active while restricting traffic to `host`, the
/// timeout is clamped to at least `min_timeout_ms`, and the response
/// body is capped at `max_bytes`.
pub(crate) fn pinned_egress_config(
    host: &str,
    timeout_ms: u64,
    min_timeout_ms: u64,
    max_bytes: usize,
    user_agent: String,
) -> EgressConfig {
    EgressConfig::new(
        timeout_ms.max(min_timeout_ms),
        true,
        vec![host.to_string()],
        max_bytes,
        user_agent,
    )
}
