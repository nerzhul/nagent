//! `llm` — `[llm]` section + `LlmAuthMode`.

use std::time::Duration;

use crate::config::file::TomlLlmConfig;
use crate::config::{
    ConfigError, env_opt, resolve_csv, resolve_opt_primitive, resolve_opt_string, resolve_primitive,
};

// the provider-facing config types
// moved to `nagent-llm` — the crate that speaks the provider wire
// format owns them. Re-exported here so every existing
// `crate::config::LlmConfig` / `crate::config::llm::…` path keeps
// resolving unchanged.
pub use nagent_llm::config::{
    LlmAuthMode, LlmConfig, LlmProvider, ReasoningDefaultLevel, ReasoningModelCapability,
};

/// Build the `internal` provider's [`LlmConfig`] from the environment
/// and the `[llm]` TOML table. Was `LlmConfig::from_env_with_toml`
/// before the P1-5 extraction moved the struct to `nagent-llm`; the
/// orphan rule then forbids re-adding inherent methods to a foreign
/// type from this crate.
pub fn llm_config_from_env_with_toml(
    toml: Option<&TomlLlmConfig>,
) -> Result<LlmConfig, ConfigError> {
    let defaults = LlmConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    let enabled = resolve_primitive(
        env_opt("LLM_ENABLED").as_deref(),
        toml.enabled,
        defaults.enabled,
        "LLM_ENABLED",
    )?;
    // The provider is resolved first because the env-var names for
    // `base_url` / `default_model` / `api_key` are provider-scoped:
    // the generic `LLM_BASE_URL` / `LLM_MODEL` / `LLM_UPSTREAM_API_KEY`
    // apply to every provider, the legacy `OLLAMA_*` names only when
    // `provider = "ollama"` (so existing deployments are untouched),
    // and `MISTRAL_API_KEY` only when `provider = "mistral"`.
    // `LLM_PROVIDER` is the strict env path (a typo is a boot
    // error); the TOML `provider` key is lenient like `auth_mode`.
    let provider = match env_opt("LLM_PROVIDER").as_deref() {
        Some(v) => {
            LlmProvider::parse(v).map_err(|e| ConfigError::InvalidEnv("LLM_PROVIDER".into(), e))?
        }
        None => toml.provider.map(LlmProvider::from).unwrap_or_default(),
    };
    // env (generic, then provider-specific legacy alias) > TOML >
    // provider default > built-in default. The provider default
    // reproduces today's `LlmConfig::default()` values for
    // `ollama`; `openai-compatible` has no default and leaves the
    // string empty for `validate()` to reject at boot.
    let base_url_env = env_opt("LLM_BASE_URL").or_else(|| match provider {
        LlmProvider::Ollama => env_opt("OLLAMA_BASE_URL"),
        _ => None,
    });
    // No fallthrough to `defaults.base_url` here: for
    // `openai-compatible` the provider default is `None` and the
    // empty string is what `validate()` turns into a startup
    // error when the proxy is enabled. For `ollama` the provider
    // default *is* the built-in default, so existing deployments
    // resolve exactly as before.
    let base_url = resolve_opt_string(base_url_env.as_deref(), toml.base_url.as_deref())
        .or_else(|| provider.default_base_url().map(str::to_string))
        .unwrap_or_default();
    let default_model_env = env_opt("LLM_MODEL").or_else(|| match provider {
        LlmProvider::Ollama => env_opt("OLLAMA_MODEL"),
        _ => None,
    });
    let default_model =
        resolve_opt_string(default_model_env.as_deref(), toml.default_model.as_deref())
            .or_else(|| provider.default_model().map(str::to_string))
            .unwrap_or_default();
    let api_key_env = match provider {
        LlmProvider::Mistral => {
            env_opt("MISTRAL_API_KEY").or_else(|| env_opt("LLM_UPSTREAM_API_KEY"))
        }
        LlmProvider::OpenAiCompatible => env_opt("LLM_UPSTREAM_API_KEY"),
        LlmProvider::Anthropic => {
            env_opt("ANTHROPIC_API_KEY").or_else(|| env_opt("LLM_UPSTREAM_API_KEY"))
        }
        LlmProvider::Ollama => {
            env_opt("OLLAMA_API_KEY").or_else(|| env_opt("LLM_UPSTREAM_API_KEY"))
        }
    };
    let api_key = resolve_opt_string(api_key_env.as_deref(), toml.api_key.as_deref());
    // Display filter for the chat model list on the internal
    // provider. Validated in `validate()`: `"all"` or a JSON array
    // of strings. Defaults to `"all"`.
    let visible_models = resolve_opt_string(
        env_opt("LLM_VISIBLE_MODELS").as_deref(),
        toml.visible_models.as_deref(),
    )
    .unwrap_or_else(|| defaults.visible_models.clone());
    let inbound_auth_key = resolve_opt_string(
        env_opt("LLM_API_KEY").as_deref(),
        toml.inbound_auth_key.as_deref(),
    );
    let auth_mode = match env_opt("LLM_AUTH_MODE").as_deref() {
        Some(v) => {
            LlmAuthMode::parse(v).map_err(|e| ConfigError::InvalidEnv("LLM_AUTH_MODE".into(), e))?
        }
        None => toml.auth_mode.map(LlmAuthMode::from).unwrap_or_default(),
    };
    let request_timeout = Duration::from_secs(resolve_primitive(
        env_opt("LLM_REQUEST_TIMEOUT_SECS").as_deref(),
        toml.request_timeout_secs,
        defaults.request_timeout.as_secs(),
        "LLM_REQUEST_TIMEOUT_SECS",
    )?);
    let cors_allow_origins = resolve_csv(
        env_opt("LLM_CORS_ALLOW_ORIGINS").as_deref(),
        toml.cors_allow_origins,
        defaults.cors_allow_origins,
    );
    let system_prompt = resolve_opt_string(
        env_opt("LLM_SYSTEM_PROMPT").as_deref(),
        toml.system_prompt.as_deref(),
    );
    let allow_user_location = resolve_primitive(
        env_opt("LLM_ALLOW_USER_LOCATION").as_deref(),
        toml.allow_user_location,
        defaults.allow_user_location,
        "LLM_ALLOW_USER_LOCATION",
    )?;
    let allow_user_timezone = resolve_primitive(
        env_opt("LLM_ALLOW_USER_TIMEZONE").as_deref(),
        toml.allow_user_timezone,
        defaults.allow_user_timezone,
        "LLM_ALLOW_USER_TIMEZONE",
    )?;
    let allow_user_reply_language = resolve_primitive(
        env_opt("LLM_ALLOW_USER_REPLY_LANGUAGE").as_deref(),
        toml.allow_user_reply_language,
        defaults.allow_user_reply_language,
        "LLM_ALLOW_USER_REPLY_LANGUAGE",
    )?;
    let allow_user_memory = resolve_primitive(
        env_opt("LLM_ALLOW_USER_MEMORY").as_deref(),
        toml.allow_user_memory,
        defaults.allow_user_memory,
        "LLM_ALLOW_USER_MEMORY",
    )?;
    let allow_user_shortcut_language = resolve_primitive(
        env_opt("LLM_ALLOW_USER_SHORTCUT_LANGUAGE").as_deref(),
        toml.allow_user_shortcut_language,
        defaults.allow_user_shortcut_language,
        "LLM_ALLOW_USER_SHORTCUT_LANGUAGE",
    )?;
    let allow_user_skills = resolve_primitive(
        env_opt("LLM_ALLOW_USER_SKILLS").as_deref(),
        toml.allow_user_skills,
        defaults.allow_user_skills,
        "LLM_ALLOW_USER_SKILLS",
    )?;
    let allow_permanent_tool_permissions = resolve_primitive(
        env_opt("LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS").as_deref(),
        toml.allow_permanent_tool_permissions,
        defaults.allow_permanent_tool_permissions,
        "LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS",
    )?;
    let llm_max_tool_rounds = resolve_primitive(
        env_opt("LLM_MAX_TOOL_ROUNDS").as_deref(),
        toml.llm_max_tool_rounds,
        defaults.llm_max_tool_rounds,
        "LLM_MAX_TOOL_ROUNDS",
    )?
    .clamp(1, 256);
    let llm_max_auto_continues = resolve_primitive(
        env_opt("LLM_MAX_AUTO_CONTINUES").as_deref(),
        toml.llm_max_auto_continues,
        defaults.llm_max_auto_continues,
        "LLM_MAX_AUTO_CONTINUES",
    )?
    .clamp(0, 64);
    // `None` is the contract for both Ollama-native knobs: the proxy
    // only injects `options.num_predict` / `options.num_ctx`
    // when the operator opts in. Resolving an env var on top of
    // `None` keeps the three-way merge (env > TOML > default)
    // intact.
    let ollama_num_predict = resolve_opt_primitive(
        env_opt("LLM_OLLAMA_NUM_PREDICT").as_deref(),
        toml.ollama_num_predict,
        "LLM_OLLAMA_NUM_PREDICT",
    )?;
    let ollama_num_ctx = resolve_opt_primitive(
        env_opt("LLM_OLLAMA_NUM_CTX").as_deref(),
        toml.ollama_num_ctx,
        "LLM_OLLAMA_NUM_CTX",
    )?;
    // Generic generation cap — forwarded as top-level `max_tokens`
    // on non-Ollama providers (see `adapt_request_body`). Same
    // `None`-means-unset contract as the two Ollama-native knobs.
    let max_tokens = resolve_opt_primitive(
        env_opt("LLM_MAX_TOKENS").as_deref(),
        toml.max_tokens,
        "LLM_MAX_TOKENS",
    )?;
    // Tool-call debug log: one flag — the
    // path. `None` = off, so the hot path never touches the disk.
    // An empty env var is treated as unset (same contract as
    // `resolve_opt_string`).
    let tool_debug_log_path = resolve_opt_string(
        env_opt("LLM_TOOL_DEBUG_LOG_PATH").as_deref(),
        toml.tool_debug_log_path.as_deref(),
    );
    let tool_debug_max_field_bytes = resolve_primitive(
        env_opt("LLM_TOOL_DEBUG_MAX_FIELD_BYTES").as_deref(),
        toml.tool_debug_max_field_bytes,
        defaults.tool_debug_max_field_bytes,
        "LLM_TOOL_DEBUG_MAX_FIELD_BYTES",
    )?
    .clamp(256, 1_048_576);
    let context_usage_in_ui = resolve_primitive(
        env_opt("LLM_CONTEXT_USAGE_IN_UI").as_deref(),
        toml.context_usage_in_ui,
        defaults.context_usage_in_ui,
        "LLM_CONTEXT_USAGE_IN_UI",
    )?;
    let auto_compact = resolve_primitive(
        env_opt("LLM_AUTO_COMPACT").as_deref(),
        toml.auto_compact,
        defaults.auto_compact,
        "LLM_AUTO_COMPACT",
    )?;
    let auto_compact_threshold_pct = resolve_primitive(
        env_opt("LLM_AUTO_COMPACT_THRESHOLD_PCT").as_deref(),
        toml.auto_compact_threshold_pct,
        defaults.auto_compact_threshold_pct,
        "LLM_AUTO_COMPACT_THRESHOLD_PCT",
    )?
    .clamp(1, 100);
    let compact_summary_max_tokens = resolve_primitive(
        env_opt("LLM_COMPACT_SUMMARY_MAX_TOKENS").as_deref(),
        toml.compact_summary_max_tokens,
        defaults.compact_summary_max_tokens,
        "LLM_COMPACT_SUMMARY_MAX_TOKENS",
    )?
    .clamp(128, 32_768);
    let context_keep_last_messages = resolve_primitive(
        env_opt("LLM_CONTEXT_KEEP_LAST_MESSAGES").as_deref(),
        toml.context_keep_last_messages,
        defaults.context_keep_last_messages,
        "LLM_CONTEXT_KEEP_LAST_MESSAGES",
    )?
    .clamp(2, 64);
    let max_context_retries = resolve_primitive(
        env_opt("LLM_MAX_CONTEXT_RETRIES").as_deref(),
        toml.max_context_retries,
        defaults.max_context_retries,
        "LLM_MAX_CONTEXT_RETRIES",
    )?
    .clamp(0, 5);
    let max_compactions_per_turn = resolve_primitive(
        env_opt("LLM_MAX_COMPACTIONS_PER_TURN").as_deref(),
        toml.max_compactions_per_turn,
        defaults.max_compactions_per_turn,
        "LLM_MAX_COMPACTIONS_PER_TURN",
    )?
    .clamp(1, 10);
    let max_retries = resolve_primitive(
        env_opt("LLM_MAX_RETRIES").as_deref(),
        toml.max_retries,
        defaults.max_retries,
        "LLM_MAX_RETRIES",
    )?
    .clamp(0, 5);
    let retry_backoff_ms = resolve_primitive(
        env_opt("LLM_RETRY_BACKOFF_MS").as_deref(),
        toml.retry_backoff_ms,
        defaults.retry_backoff_ms,
        "LLM_RETRY_BACKOFF_MS",
    )?
    .clamp(100, 10_000);
    let tool_prompt_summarize = resolve_primitive(
        env_opt("LLM_TOOL_PROMPT_SUMMARIZE").as_deref(),
        toml.tool_prompt_summarize,
        defaults.tool_prompt_summarize,
        "LLM_TOOL_PROMPT_SUMMARIZE",
    )?;
    let tool_prompt_max_chars = resolve_primitive(
        env_opt("LLM_TOOL_PROMPT_MAX_CHARS").as_deref(),
        toml.tool_prompt_max_chars,
        defaults.tool_prompt_max_chars,
        "LLM_TOOL_PROMPT_MAX_CHARS",
    )?
    .clamp(256, 1_048_576);
    let context_warn_pct = resolve_primitive(
        env_opt("LLM_CONTEXT_WARN_PCT").as_deref(),
        toml.context_warn_pct,
        defaults.context_warn_pct,
        "LLM_CONTEXT_WARN_PCT",
    )?
    .clamp(1, 100);
    // The env var carries a JSON object; TOML carries the table
    // directly. Env wins wholesale when it parses (a partial merge
    // would make "which key won" unpredictable for the operator).
    let model_context_lengths = match env_opt("LLM_MODEL_CONTEXT_LENGTHS") {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<std::collections::BTreeMap<String, u64>>(&raw).map_err(|e| {
                ConfigError::Invalid(format!(
                    "LLM_MODEL_CONTEXT_LENGTHS must be a JSON object of model name to token \
                 count: {e}"
                ))
            })?
        }
        _ => toml.model_context_lengths.clone(),
    };
    // The env var carries a JSON array; TOML carries the table
    // array. Env wins wholesale when it parses, mirroring
    // `LLM_MODEL_CONTEXT_LENGTHS`.
    let reasoning_models = match env_opt("LLM_REASONING_MODELS") {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<Vec<ReasoningModelCapability>>(&raw).map_err(|e| {
                ConfigError::Invalid(format!(
                    "LLM_REASONING_MODELS must be a JSON array of \
                     {{\"patterns\": [...], \"levels\": [...]}} entries: {e}"
                ))
            })?
        }
        _ => toml.reasoning_models.clone(),
    };
    let reasoning_default = match env_opt("LLM_REASONING_DEFAULT").as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            ReasoningDefaultLevel::parse(raw).ok_or_else(|| {
                ConfigError::InvalidEnv(
                    "LLM_REASONING_DEFAULT".into(),
                    format!("expected auto, off, low, medium or high, got `{raw}`"),
                )
            })?
        }
        _ => toml.reasoning_default.unwrap_or_default(),
    };
    // Subtask model selection knobs. `subtask_model` is the operator
    // default (tier 3 of the ladder — below the tool argument and the
    // per-user Settings preference, above inheriting the parent
    // model); `subtask_models_allowlist` is the hard rail on the two
    // choice tiers above it.
    let subtask_model = resolve_opt_string(
        env_opt("LLM_SUBTASK_MODEL").as_deref(),
        toml.subtask_model.as_deref(),
    );
    let subtask_models_allowlist = resolve_csv(
        env_opt("LLM_SUBTASK_MODELS_ALLOWLIST").as_deref(),
        toml.subtask_models_allowlist,
        defaults.subtask_models_allowlist,
    );
    let prompt_presets_dir = resolve_opt_string(
        env_opt("LLM_PROMPT_PRESETS_DIR").as_deref(),
        toml.prompt_presets_dir.as_deref(),
    );

    Ok(LlmConfig {
        enabled,
        provider,
        base_url,
        default_model,
        visible_models,
        api_key,
        inbound_auth_key,
        auth_mode,
        request_timeout,
        cors_allow_origins,
        system_prompt,
        allow_user_location,
        allow_user_timezone,
        allow_user_reply_language,
        allow_user_memory,
        allow_user_shortcut_language,
        allow_user_skills,
        allow_permanent_tool_permissions,
        llm_max_tool_rounds,
        llm_max_auto_continues,
        ollama_num_predict,
        ollama_num_ctx,
        max_tokens,
        tool_debug_log_path,
        tool_debug_max_field_bytes,
        context_usage_in_ui,
        auto_compact,
        auto_compact_threshold_pct,
        compact_summary_max_tokens,
        model_context_lengths,
        reasoning_models,
        reasoning_default,
        context_keep_last_messages,
        max_context_retries,
        max_compactions_per_turn,
        max_retries,
        retry_backoff_ms,
        tool_prompt_summarize,
        tool_prompt_max_chars,
        context_warn_pct,
        subtask_model,
        subtask_models_allowlist,
        prompt_presets_dir,
    })
}

/// Fail-closed startup validation, called from
/// `app::build_app` before the LLM client is built.
///
/// - `provider = "mistral"` without an outbound `api_key` is a
///   hard error naming the env vars / TOML key that fix it — a
///   hosted provider cannot work keyless, and failing at boot is
///   far better than a 401 on every chat round.
/// - `provider = "openai-compatible"` without `base_url` /
///   `default_model` is a hard error (there is no sane default
///   for an arbitrary upstream).
/// - `provider = "mistral"` with a `base_url` host other than
///   `api.mistral.ai` is allowed (Mistral-compatible gateways,
///   Azure AI) but logged at `WARN` with the resolved host.
/// - any provider with a non-loopback `base_url` over plain
///   `http://` while an `api_key` is set logs a `WARN` — the
///   bearer token would cross the wire in cleartext.
///
/// Skipped entirely when `enabled = false` (the `/v1/*` routes
/// are not registered, so the values are inert).
pub fn validate_llm_config(cfg: &LlmConfig) -> Result<(), ConfigError> {
    for entry in &cfg.reasoning_models {
        if entry.patterns.is_empty() {
            return Err(ConfigError::Invalid(
                "[llm].reasoning_models entries need at least one pattern".into(),
            ));
        }
        for level in &entry.levels {
            if !matches!(level.as_str(), "low" | "medium" | "high") {
                return Err(ConfigError::Invalid(format!(
                    "[llm].reasoning_models: unknown reasoning level `{level}` \
                     (expected low, medium or high)"
                )));
            }
        }
    }
    if !cfg.enabled {
        return Ok(());
    }
    match cfg.provider {
        LlmProvider::Mistral => {
            if cfg
                .api_key
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                return Err(ConfigError::InvalidLlm(
                    "[llm] provider = \"mistral\" requires an outbound API key: \
                     set MISTRAL_API_KEY (or LLM_UPSTREAM_API_KEY) or [llm].api_key"
                        .into(),
                ));
            }
        }
        LlmProvider::OpenAiCompatible => {
            if cfg.base_url.trim().is_empty() {
                return Err(ConfigError::InvalidLlm(
                    "[llm] provider = \"openai-compatible\" requires base_url: \
                     set LLM_BASE_URL or [llm].base_url"
                        .into(),
                ));
            }
            if cfg.default_model.trim().is_empty() {
                return Err(ConfigError::InvalidLlm(
                    "[llm] provider = \"openai-compatible\" requires default_model: \
                     set LLM_MODEL or [llm].default_model"
                        .into(),
                ));
            }
        }
        LlmProvider::Anthropic => {
            if cfg
                .api_key
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                return Err(ConfigError::InvalidLlm(
                    "[llm] provider = \"anthropic\" requires an outbound API key: \
                     set ANTHROPIC_API_KEY (or LLM_UPSTREAM_API_KEY) or [llm].api_key"
                        .into(),
                ));
            }
        }
        LlmProvider::Ollama => {}
    }
    // `visible_models` must be the JSON string `"all"` or a JSON
    // array of non-empty strings; anything else is a boot error so
    // a typo never silently hides every model from the chat UI.
    match serde_json::from_str::<serde_json::Value>(&cfg.visible_models) {
        Ok(serde_json::Value::String(s)) if s == "all" => {}
        Ok(serde_json::Value::Array(items))
            if items
                .iter()
                .all(|v| v.as_str().is_some_and(|m| !m.trim().is_empty())) => {}
        _ => {
            return Err(ConfigError::InvalidLlm(
                "[llm].visible_models must be the JSON string \"all\" or a JSON array \
                 of model ids (LLM_VISIBLE_MODELS)"
                    .into(),
            ));
        }
    }
    if let Ok(parsed) = url::Url::parse(&cfg.base_url) {
        let host = parsed.host_str().unwrap_or("");
        if cfg.provider == LlmProvider::Mistral && host != "api.mistral.ai" {
            tracing::warn!(
                provider = "mistral",
                host,
                "[llm] provider = \"mistral\" with a non-default base_url host; \
                 assuming a Mistral-compatible gateway (Azure AI, …)"
            );
        }
        let loopback = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => ip.is_loopback(),
            Err(_) => host == "localhost" || host.ends_with(".localhost"),
        };
        if parsed.scheme() == "http" && !loopback && cfg.api_key.is_some() {
            tracing::warn!(
                base_url = %cfg.base_url,
                "[llm] non-loopback base_url over plain http:// with an api_key set — \
                 the upstream bearer token crosses the wire in cleartext; use https://"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_auth_mode_parse_accepts_known_values() {
        // Lowercase + trimmed variants all map to the same variant so
        // an operator can hand-type either case.
        assert!(matches!(
            LlmAuthMode::parse("bearer").unwrap(),
            LlmAuthMode::Bearer
        ));
        assert!(matches!(
            LlmAuthMode::parse("FORWARD").unwrap(),
            LlmAuthMode::Forward
        ));
        assert!(matches!(
            LlmAuthMode::parse(" Disabled ").unwrap(),
            LlmAuthMode::Disabled
        ));
    }

    #[test]
    fn llm_auth_mode_parse_rejects_unknown_values() {
        // A typo in the env var must surface as an error so the
        // operator sees it at boot rather than silently reverting to
        // the default and wondering why their `Authorization` header
        // is being ignored.
        let err = LlmAuthMode::parse("barer").unwrap_err();
        assert!(
            err.contains("bearer") && err.contains("barer"),
            "error must list valid options and echo the offending value, got: {err}"
        );
    }

    #[test]
    fn llm_auth_mode_default_is_forward() {
        // Documented default: `forward` preserves the pre-auth
        // behaviour so an upgrade does not break deployments that
        // already gate the proxy via a reverse proxy.
        assert!(matches!(LlmAuthMode::default(), LlmAuthMode::Forward));
    }

    #[test]
    fn llm_config_default_keeps_inbound_auth_key_unset() {
        // Default-on path: `LLM_API_KEY` and `LLM_AUTH_MODE` are unset,
        // so the auth gate is a no-op. The `main` warning only fires
        // when the operator binds a non-loopback address AND sets
        // `LLM_AUTH_MODE=disabled` explicitly — leaving both at their
        // defaults must stay silent.
        let cfg = LlmConfig::default();
        assert!(cfg.inbound_auth_key.is_none());
        assert!(matches!(cfg.auth_mode, LlmAuthMode::Forward));
    }

    #[test]
    fn llm_allow_user_location_env_overrides_toml_and_default() {
        // The kill-switch defaults to true so consent in the UI is the
        // primary gate; the env var still beats the TOML file (defence
        // in depth for sensitive deployments).
        let default = LlmConfig::default().allow_user_location;
        assert!(default, "allow_user_location must default to true");
        let from_env = resolve_primitive(
            Some("false"),
            Some(true),
            default,
            "LLM_ALLOW_USER_LOCATION",
        )
        .expect("env 'false' must parse");
        assert!(!from_env, "env var must beat TOML when both are set");
        let from_toml = resolve_primitive(None, Some(false), default, "LLM_ALLOW_USER_LOCATION")
            .expect("toml bool must parse");
        assert!(!from_toml, "TOML value must apply when env is unset");
        let from_default =
            resolve_primitive::<bool>(None, None, default, "LLM_ALLOW_USER_LOCATION")
                .expect("default must parse");
        assert!(from_default, "default must win when neither is set");
    }

    #[test]
    fn llm_allow_user_timezone_env_overrides_toml_and_default() {
        // Same precedence contract as `allow_user_location`, exercised
        // on the new timezone kill-switch. The two flags must
        // resolve independently — a future refactor that shares the
        // resolve call between them would silently couple the
        // behaviour and this test would catch it.
        let default = LlmConfig::default().allow_user_timezone;
        assert!(default, "allow_user_timezone must default to true");
        let from_env = resolve_primitive(
            Some("false"),
            Some(true),
            default,
            "LLM_ALLOW_USER_TIMEZONE",
        )
        .expect("env 'false' must parse");
        assert!(!from_env, "env var must beat TOML when both are set");
        let from_toml = resolve_primitive(None, Some(false), default, "LLM_ALLOW_USER_TIMEZONE")
            .expect("toml bool must parse");
        assert!(!from_toml, "TOML value must apply when env is unset");
        let from_default =
            resolve_primitive::<bool>(None, None, default, "LLM_ALLOW_USER_TIMEZONE")
                .expect("default must parse");
        assert!(from_default, "default must win when neither is set");
    }

    #[test]
    fn llm_provider_parse_accepts_known_values() {
        assert!(matches!(
            LlmProvider::parse("ollama").unwrap(),
            LlmProvider::Ollama
        ));
        assert!(matches!(
            LlmProvider::parse(" OpenAI-Compatible ").unwrap(),
            LlmProvider::OpenAiCompatible
        ));
        assert!(matches!(
            LlmProvider::parse("MISTRAL").unwrap(),
            LlmProvider::Mistral
        ));
    }

    #[test]
    fn llm_provider_parse_rejects_unknown_values() {
        // A typo in `LLM_PROVIDER` must surface as an error at boot,
        // not silently revert to ollama.
        let err = LlmProvider::parse("mistrall").unwrap_err();
        assert!(
            err.contains("mistral") && err.contains("mistrall"),
            "error must list valid options and echo the value, got: {err}"
        );
    }

    #[test]
    fn llm_provider_toml_from_is_lenient() {
        // Same contract as `LlmAuthMode::from`: a typo in the TOML file
        // falls back to the default instead of blocking boot.
        assert!(matches!(
            LlmProvider::from("bogus".to_string()),
            LlmProvider::Ollama
        ));
        assert!(matches!(
            LlmProvider::from("mistral".to_string()),
            LlmProvider::Mistral
        ));
    }

    #[test]
    fn llm_provider_default_is_ollama_with_today_defaults() {
        // Backward compatibility: the default provider reproduces the
        // historical base_url / default_model exactly.
        let cfg = LlmConfig::default();
        assert!(matches!(cfg.provider, LlmProvider::Ollama));
        assert_eq!(cfg.base_url, "http://localhost:11434");
        assert_eq!(cfg.default_model, "llama3.1");
        assert!(cfg.max_tokens.is_none());
        assert!(LlmProvider::default().default_base_url() == Some("http://localhost:11434"));
        assert_eq!(LlmProvider::default().default_model(), Some("llama3.1"));
    }

    #[test]
    fn llm_provider_per_provider_defaults() {
        assert_eq!(
            LlmProvider::Mistral.default_base_url(),
            Some("https://api.mistral.ai/v1")
        );
        assert_eq!(
            LlmProvider::Mistral.default_model(),
            Some("mistral-small-latest")
        );
        // `openai-compatible` has no defaults — `validate()` turns the
        // empty resolution into a startup error when enabled.
        assert!(LlmProvider::OpenAiCompatible.default_base_url().is_none());
        assert!(LlmProvider::OpenAiCompatible.default_model().is_none());
    }

    #[test]
    fn llm_provider_toml_resolution_applies_per_provider_defaults() {
        // TOML-only path (env unset in CI): `provider = "mistral"`
        // must yield the Mistral base_url / model defaults without
        // any env var. `validate()` is NOT called here (it runs in
        // `build_app`), so the missing API key does not fail this
        // resolution test.
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                provider = "mistral"
                enabled = true
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert!(matches!(cfg.provider, LlmProvider::Mistral));
        assert_eq!(cfg.base_url, "https://api.mistral.ai/v1");
        assert_eq!(cfg.default_model, "mistral-small-latest");
    }

    #[test]
    fn reasoning_models_load_from_toml_with_level_default() {
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                [[reasoning_models]]
                patterns = ["qwen4*"]
                levels = ["low", "medium"]
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.reasoning_models.len(), 1);
        assert_eq!(cfg.reasoning_models[0].patterns, vec!["qwen4*"]);
        assert_eq!(cfg.reasoning_models[0].levels, vec!["low", "medium"]);

        // Levels omitted => all three honoured.
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                [[reasoning_models]]
                patterns = ["local-thinker*"]
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.reasoning_models[0].levels.len(), 3);
    }

    #[test]
    fn reasoning_models_validation_rejects_bad_entries() {
        let mut cfg = LlmConfig {
            enabled: true,
            ..LlmConfig::default()
        };
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec![],
            levels: vec![],
        }];
        assert!(
            validate_llm_config(&cfg).is_err(),
            "empty patterns must fail"
        );
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["qwen4*".into()],
            levels: vec!["banana".into()],
        }];
        assert!(
            validate_llm_config(&cfg).is_err(),
            "unknown levels must fail"
        );
        cfg.reasoning_models = vec![ReasoningModelCapability {
            patterns: vec!["qwen4*".into()],
            levels: vec!["high".into()],
        }];
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_provider_toml_base_url_and_model_override_provider_default() {
        // An explicit TOML base_url / default_model beats the provider
        // default (gateway / pinned-model case).
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                provider = "mistral"
                base_url = "https://my-gateway.example.com/v1"
                default_model = "mistral-large-latest"
                max_tokens = 4096
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.base_url, "https://my-gateway.example.com/v1");
        assert_eq!(cfg.default_model, "mistral-large-latest");
        assert_eq!(cfg.max_tokens, Some(4096));
    }

    #[test]
    fn llm_provider_default_resolution_keeps_ollama_defaults() {
        // No `[llm]` section at all → provider ollama, historical
        // defaults, no API key.
        let cfg = llm_config_from_env_with_toml(None).expect("config must load");
        assert!(matches!(cfg.provider, LlmProvider::Ollama));
        assert_eq!(cfg.base_url, "http://localhost:11434");
        assert_eq!(cfg.default_model, "llama3.1");
        assert!(cfg.api_key.is_none());
    }

    #[test]
    fn llm_allow_user_shortcut_language_defaults_true_and_toml_false_wins() {
        // The story-language kill-switch defaults to `true` (the
        // per-user picker is the primary gate) and an explicit TOML
        // `allow_user_shortcut_language = false` flips it — same
        // resolution contract as the other `allow_user_*` flags.
        let cfg = llm_config_from_env_with_toml(None).expect("config must load");
        assert!(cfg.allow_user_shortcut_language);
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                allow_user_shortcut_language = false
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert!(!cfg.allow_user_shortcut_language);
    }

    #[test]
    fn llm_validate_fails_closed_for_mistral_without_api_key() {
        let cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Mistral,
            base_url: "https://api.mistral.ai/v1".into(),
            default_model: "mistral-small-latest".into(),
            api_key: None,
            ..LlmConfig::default()
        };
        let err = validate_llm_config(&cfg).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("MISTRAL_API_KEY") && msg.contains("[llm].api_key"),
            "error must name the env var and the TOML key, got: {msg}"
        );
    }

    #[test]
    fn llm_validate_accepts_mistral_with_api_key() {
        let cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Mistral,
            api_key: Some("sk-test".into()),
            ..LlmConfig::default()
        };
        let cfg = LlmConfig {
            base_url: "https://api.mistral.ai/v1".into(),
            default_model: "mistral-small-latest".into(),
            ..cfg
        };
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_validate_fails_for_openai_compatible_without_base_url_or_model() {
        let cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::OpenAiCompatible,
            base_url: String::new(),
            default_model: String::new(),
            ..LlmConfig::default()
        };
        let err = validate_llm_config(&cfg).unwrap_err();
        assert!(err.to_string().contains("base_url"), "got: {err}");
        let cfg = LlmConfig {
            base_url: "http://localhost:8000/v1".into(),
            ..cfg
        };
        let err = validate_llm_config(&cfg).unwrap_err();
        assert!(err.to_string().contains("default_model"), "got: {err}");
        let cfg = LlmConfig {
            default_model: "my-model".into(),
            ..cfg
        };
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_validate_skipped_when_disabled() {
        // `enabled = false` → the /v1/* routes are not registered, so
        // even a keyless mistral config must not block boot.
        let cfg = LlmConfig {
            enabled: false,
            provider: LlmProvider::Mistral,
            api_key: None,
            ..LlmConfig::default()
        };
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_validate_warns_but_allows_custom_mistral_gateway() {
        // A non-api.mistral.ai host is allowed (WARN only) — the
        // warning itself is a log line, so the assertion is just that
        // validation passes.
        let cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Mistral,
            base_url: "https://azure-mistral.example.com/v1".into(),
            default_model: "mistral-small-latest".into(),
            api_key: Some("sk-test".into()),
            ..LlmConfig::default()
        };
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_validate_allows_loopback_http_with_api_key() {
        // The cleartext warning only fires for NON-loopback http
        // upstreams; a loopback Ollama with a key is the historical
        // setup and must stay silent.
        let cfg = LlmConfig {
            enabled: true,
            provider: LlmProvider::Ollama,
            base_url: "http://localhost:11434".into(),
            api_key: Some("key".into()),
            ..LlmConfig::default()
        };
        assert!(validate_llm_config(&cfg).is_ok());
        let cfg = LlmConfig {
            base_url: "http://192.0.2.10:11434".into(),
            ..cfg
        };
        // Still Ok — the cleartext case is a WARN, not a hard error.
        assert!(validate_llm_config(&cfg).is_ok());
    }

    #[test]
    fn llm_allow_user_reply_language_env_overrides_toml_and_default() {
        // Mirror of the two existing kill-switch precedence tests for
        // the new reply-language flag. Kept structurally identical so
        // a future refactor that shares the resolve call between the
        // three flags would silently couple the behaviour and this
        // test would catch it.
        let default = LlmConfig::default().allow_user_reply_language;
        assert!(default, "allow_user_reply_language must default to true");
        let from_env = resolve_primitive(
            Some("false"),
            Some(true),
            default,
            "LLM_ALLOW_USER_REPLY_LANGUAGE",
        )
        .expect("env 'false' must parse");
        assert!(!from_env, "env var must beat TOML when both are set");
        let from_toml =
            resolve_primitive(None, Some(false), default, "LLM_ALLOW_USER_REPLY_LANGUAGE")
                .expect("toml bool must parse");
        assert!(!from_toml, "TOML value must apply when env is unset");
        let from_default =
            resolve_primitive::<bool>(None, None, default, "LLM_ALLOW_USER_REPLY_LANGUAGE")
                .expect("default must parse");
        assert!(from_default, "default must win when neither is set");
    }

    #[test]
    fn llm_tool_debug_log_defaults_off_with_4096_cap() {
        // Off by default: no path, and the truncation cap defaults to
        // 4096 bytes. The log only exists when the operator sets a
        // path, so the hot path never touches the disk.
        let cfg = llm_config_from_env_with_toml(None).expect("config must load");
        assert!(cfg.tool_debug_log_path.is_none());
        assert_eq!(cfg.tool_debug_max_field_bytes, 4096);
    }

    #[test]
    fn llm_tool_debug_log_toml_path_and_cap_resolve() {
        // TOML path (env unset in CI): the path and the cap come from
        // the `[llm]` section; the cap is clamped into range.
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                tool_debug_log_path = "/tmp/nagent-tool-debug.jsonl"
                tool_debug_max_field_bytes = 8192
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(
            cfg.tool_debug_log_path.as_deref(),
            Some("/tmp/nagent-tool-debug.jsonl")
        );
        assert_eq!(cfg.tool_debug_max_field_bytes, 8192);
    }

    #[test]
    fn llm_tool_debug_log_cap_is_clamped_into_range() {
        // A nonsensical cap must not blow up the log lines: clamped
        // to 256..=1MiB at resolution time.
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                tool_debug_log_path = "/tmp/nagent-tool-debug.jsonl"
                tool_debug_max_field_bytes = 10
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.tool_debug_max_field_bytes, 256);
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                tool_debug_max_field_bytes = 99999999
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.tool_debug_max_field_bytes, 1_048_576);
    }

    #[test]
    fn llm_subtask_model_knobs_resolve_from_toml_and_default_unset() {
        // TOML-only path (env unset in CI): the operator default and
        // the allowlist rail resolve from the `[llm]` table; with no
        // `[llm]` section both stay unset (subtasks inherit the
        // parent turn's model, no rail).
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                subtask_model = "internal/qwen3:32b"
                subtask_models_allowlist = ["internal/qwen*", "perso/*"]
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(cfg.subtask_model.as_deref(), Some("internal/qwen3:32b"));
        assert_eq!(
            cfg.subtask_models_allowlist,
            vec!["internal/qwen*".to_string(), "perso/*".to_string()]
        );

        let cfg = llm_config_from_env_with_toml(None).expect("config must load");
        assert!(cfg.subtask_model.is_none());
        assert!(cfg.subtask_models_allowlist.is_empty());
    }

    #[test]
    fn llm_prompt_presets_dir_resolves_from_toml_and_defaults_unset() {
        // TOML-only path (env unset in CI): the operator presets
        // directory resolves from the `[llm]` table; with no `[llm]`
        // section it stays unset (embedded presets only).
        let toml: crate::config::file::TomlLlmConfig = toml::from_str(
            r#"
                prompt_presets_dir = "/etc/nagent/prompts"
            "#,
        )
        .unwrap();
        let cfg = llm_config_from_env_with_toml(Some(&toml)).expect("config must load");
        assert_eq!(
            cfg.prompt_presets_dir.as_deref(),
            Some("/etc/nagent/prompts")
        );

        let cfg = llm_config_from_env_with_toml(None).expect("config must load");
        assert!(cfg.prompt_presets_dir.is_none());
    }
}
