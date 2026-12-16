//! Egress posture lock tests (P2-5 maintainability bundle).
//!
//! The single-host REST agents each project their config into an
//! [`EgressConfig`](crate::EgressConfig) through a thin
//! `egress_config_for` wrapper on the shared
//! [`pinned_egress_config`](super::egress_util::pinned_egress_config)
//! builder. The wrappers look interchangeable but their arguments are
//! load-bearing security pins: the hostname allow-list keeps the SSRF
//! pre-flight active on exactly the intended host, the timeout floor
//! bounds slow-loris style upstreams, the byte cap bounds memory, and
//! the User-Agent identifies the agent upstream.
//!
//! This module locks each agent's resulting config so a future
//! refactor (or a "dedup the wrappers" pass) cannot silently move a
//! pin. If a pin legitimately changes, the failing test is the
//! forcing function for a conscious re-review.
//!
//! Consolidated plan §4.3 (maintainability bundle): "shared
//! `egress_config_for` (still defined in 5 agent files)" — the
//! wrappers stay per-agent (their differences ARE the posture); the
//! locks are what makes that safe.
//!
//! Feature-gating: each agent test carries its own cargo feature gate
//! (the agent modules are feature-gated), so the shared helpers and
//! the config paths are fully qualified / feature-gated to keep the
//! module warning-free under every feature combination.

#[cfg(any(
    feature = "weather-agent",
    feature = "stock-agent",
    feature = "stock-agent-stooq",
    feature = "dictionary-agent",
    feature = "wikipedia-agent"
))]
const UA_SUFFIX: &str = "(+https://github.com/nagent/nagent)";

#[cfg(any(
    feature = "weather-agent",
    feature = "stock-agent",
    feature = "stock-agent-stooq",
    feature = "dictionary-agent",
    feature = "wikipedia-agent"
))]
fn versioned_ua(agent: &str) -> String {
    format!("nagent-{agent}/{} {UA_SUFFIX}", env!("CARGO_PKG_VERSION"))
}

#[cfg(any(
    feature = "weather-agent",
    feature = "stock-agent",
    feature = "stock-agent-stooq",
    feature = "dictionary-agent",
    feature = "wikipedia-agent"
))]
fn assert_common_posture(cfg: &crate::EgressConfig, expected_host: &str, expected_ua: &str) {
    // The host allow-list is the pin: exactly one host, no wildcards,
    // and `allow_public = true` only because the single pinned host
    // is the intended upstream.
    assert_eq!(
        cfg.allowlist,
        vec![expected_host.to_string()],
        "the egress allow-list must pin exactly `{expected_host}`"
    );
    assert!(
        cfg.allow_public,
        "pinned-host agents allow public IPs for their one host"
    );
    assert_eq!(cfg.user_agent, expected_ua, "the User-Agent pin moved");
}

#[test]
#[cfg(feature = "weather-agent")]
fn weather_egress_pins_the_configured_host_with_a_1s_floor() {
    let cfg = crate::WeatherAgentConfig {
        api_key: "k".into(),
        timeout_ms: 500, // below the floor — the clamp must win
        base_url: "https://api.weatherapi.com/v1/".into(),
    };
    let egress = super::weather_agent::egress_config_for(&cfg);
    assert_common_posture(
        &egress,
        "api.weatherapi.com",
        &versioned_ua("weather-agent"),
    );
    assert_eq!(
        egress.timeout_ms, 1_000,
        "the weather floor is 1000 ms — a faster upstream config must not slow the clamp away"
    );
    assert_eq!(
        egress.max_bytes,
        128 * 1024,
        "the weather response cap moved"
    );
}

#[test]
#[cfg(feature = "weather-agent")]
fn weather_egress_follows_a_self_hosted_base_url() {
    // The pin moves WITH the base_url knob (loopback stub tests,
    // self-hosted proxies) — it never widens beyond the one host.
    let cfg = crate::WeatherAgentConfig {
        api_key: "k".into(),
        timeout_ms: 9_000,
        base_url: "http://127.0.0.1:9999/v1/".into(),
    };
    let egress = super::weather_agent::egress_config_for(&cfg);
    assert_eq!(egress.allowlist, vec!["127.0.0.1".to_string()]);
    assert_eq!(egress.timeout_ms, 9_000, "above the floor, the config wins");
}

#[test]
#[cfg(feature = "stock-agent")]
fn stock_egress_pins_the_configured_host_with_the_shared_floor() {
    let cfg = crate::StockAgentConfig {
        timeout_ms: 1_000,
        api_key: "k".into(),
        base_url: "https://api.twelvedata.com/".into(),
        requests_per_minute: 8,
    };
    let egress = super::stock_agent::egress_config_for(&cfg);
    assert_common_posture(&egress, "api.twelvedata.com", &versioned_ua("stock-agent"));
    // The shared stock floor + cap (locked literals — `HTTP_TIMEOUT_MS`
    // / `MAX_UPSTREAM_BYTES` are private to the agent module).
    assert_eq!(egress.timeout_ms, 8_000, "the stock timeout floor moved");
    assert_eq!(egress.max_bytes, 16 * 1024, "the stock response cap moved");
}

#[test]
#[cfg(feature = "stock-agent-stooq")]
fn stock_stooq_egress_pins_the_hardcoded_stooq_host() {
    // The legacy Stooq path has no base-url knob: the pin is
    // hard-coded and MUST NOT follow any config field.
    let cfg = crate::StockAgentConfig {
        timeout_ms: 60_000,
        api_key: "k".into(),
        base_url: "https://api.twelvedata.com/".into(),
        requests_per_minute: 8,
    };
    let egress = super::stock_agent_stooq::egress_config_for(&cfg);
    assert_common_posture(&egress, "stooq.com", &versioned_ua("stock-agent"));
    assert_eq!(
        egress.timeout_ms, 60_000,
        "above the floor, the config wins"
    );
    assert_eq!(egress.max_bytes, 16 * 1024, "the Stooq response cap moved");
}

#[test]
#[cfg(feature = "dictionary-agent")]
fn dictionary_egress_pins_the_configured_host_with_a_1s_floor() {
    let cfg = crate::DictionaryAgentConfig {
        timeout_ms: 100,
        base_url: "https://api.dictionaryapi.dev/api/v2/".into(),
    };
    let egress = super::dictionary_agent::egress_config_for(&cfg);
    assert_common_posture(
        &egress,
        "api.dictionaryapi.dev",
        &versioned_ua("dictionary-agent"),
    );
    assert_eq!(egress.timeout_ms, 1_000, "the dictionary floor is 1000 ms");
    assert_eq!(
        egress.max_bytes,
        128 * 1024,
        "the dictionary response cap moved"
    );
}

#[test]
#[cfg(feature = "wikipedia-agent")]
fn wikipedia_egress_pins_the_configured_host_and_keeps_the_configured_ua() {
    // Wikimedia rejects clients without a descriptive User-Agent, so
    // the UA is the config's (not the versioned agent string).
    let cfg = crate::WikipediaAgentConfig {
        timeout_ms: 5_000,
        base_url: "https://en.wikipedia.org/w/".into(),
        user_agent: "nagent-wiki/1.0 (contact: ops@example.com)".into(),
    };
    let egress = super::wikipedia_agent::egress_config_for(&cfg);
    assert_common_posture(&egress, "en.wikipedia.org", &cfg.user_agent);
    assert_eq!(egress.timeout_ms, 5_000);
    assert_eq!(
        egress.max_bytes,
        64 * 1024,
        "the wikipedia response cap moved"
    );
}

#[test]
fn web_fetch_egress_is_a_pure_config_projection_with_default_deny() {
    // `web_fetch` / `link_preview` are the opposite posture: the
    // operator config IS the egress config, and the defaults are
    // default-deny (no public IPs, empty allow-list).
    let cfg = crate::WebFetchAgentConfig::default();
    let egress = super::web_fetch::egress_config_for(&cfg);
    assert!(
        !cfg.allow_public,
        "the web_fetch default must stay default-deny for public IPs"
    );
    assert!(
        !egress.allow_public,
        "default-deny must survive the projection"
    );
    assert!(
        egress.allowlist.is_empty(),
        "the default allow-list must stay empty"
    );
    assert_eq!(egress.timeout_ms, cfg.timeout_ms);
    assert_eq!(egress.max_bytes, cfg.max_bytes);
    assert_eq!(egress.user_agent, cfg.user_agent);
    // The projection is total: link_preview rides the same function,
    // so a drift here would move both agents at once.
    let projected = super::web_fetch::web_egress_config(&cfg);
    assert_eq!(projected.timeout_ms, egress.timeout_ms);
    assert_eq!(projected.max_bytes, egress.max_bytes);
    assert_eq!(projected.user_agent, egress.user_agent);
    assert_eq!(projected.allow_public, egress.allow_public);
    assert_eq!(projected.allowlist, egress.allowlist);
}
