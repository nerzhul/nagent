//! Optional TOML configuration file.
//!
//! Loaded only when the operator passes `--config <path>` on the
//! command line. Every field is `Option<T>` so a partial file is
//! allowed and unknown fields are rejected up-front (`deny_unknown_fields`)
//! — typos in section / key names should never silently fall back to the
//! default.
//!
//! ## Precedence
//!
//! For every knob, the resolved value follows this priority order
//! (highest wins):
//!
//! 1. Environment variable (or `.env` value — same precedence).
//! 2. TOML file value (when `--config` is used and the key is present).
//! 3. Hardcoded default.
//!
//! Env vars winning over TOML is the intentional choice: it keeps the
//! 12-factor contract working (container `ConfigMap` and `.env` still
//! override file content), so the TOML file becomes the per-deployment
//! defaults file rather than a hard lock-in.
//!
//! ## Schema
//!
//! ```toml
//! [server]
//! bind_addr = "0.0.0.0:8080"
//!
//! # HTTP transport guardrails (S-1)
//! [server.limits]
//! request_timeout_ms = 30_000        # TimeoutLayer on non-streaming routes
//! body_limit_bytes = 2_097_152       # DefaultBodyLimit on /v1/* and /api/*
//!
//! # Rate limit (per source IP, LLM proxy)
//! [server.rate_limits]
//! llm_per_min = 30
//!
//! # LLM proxy (Ollama or any OpenAI-compatible upstream)
//! [llm]
//! enabled = false
//! base_url = "http://localhost:11434"
//! default_model = "llama3.1"
//! api_key = ""
//! request_timeout_secs = 120
//! cors_allow_origins = []
//! # system_prompt = "You are a strict, concise assistant."    # see LLM_SYSTEM_PROMPT
//!
//! # Chat agents — top-level flags + per-tool sub-sections
//! [agents]
//! enabled = true
//! llm_max_tool_rounds = 4
//!
//! [agents.web_fetch]
//! allow_public = false
//! allowlist = ["example.com", "*.wikipedia.org"]
//! max_bytes = 2_097_152
//! timeout_ms = 30_000
//!
//! [agents.get_weather]
//! api_key = ""
//! timeout_ms = 8_000
//! base_url = "https://api.weatherapi.com"
//!
//! # Authentication . When `enabled = false` (the default) the
//! # server keeps the single-user trust boundary: no login
//! # routes, no /api/me, no RequireAuth layer. Turning this on REQUIRES
//! # `[auth.db]` to point at a reachable SQL store (sqlite or postgres);
//! # the server refuses to boot otherwise. See README "Authentication"
//! # for the bootstrap walkthrough.
//! [auth]
//! enabled = false
//! backends = ["local"]                       # subset of: local, oidc, passkey
//! public_url = "https://nagent.example.com"  # scheme + host (no trailing slash)
//! session_ttl_days = 7                       # absolute, NOT sliding; range 1..=90
//! csrf_header = "x-csrf-token"
//!
//! [auth.db]
//! backend = "sqlite"                         # "sqlite" | "postgres"
//! url = "sqlite://./data/auth.db?mode=rwc"
//! max_connections = 16
//!
//! [auth.password]
//! argon2_memory_kib = 19456                  # OWASP 2025 default
//! argon2_iterations = 2
//! argon2_parallelism = 1
//! min_password_length = 8
//! allow_registration = true                  # logged-in users can create accounts
//!
//! [auth.oidc]
//! auto_provision = true
//! issuer = "https://keycloak.example.com/realms/nagent"
//! client_id = "nagent"
//! client_secret = ""                         # env: NAGENT_AUTH_OIDC_CLIENT_SECRET
//! scopes = ["openid", "email", "profile"]
//! required_groups = []
//! role_claim = "groups"
//!
//! [auth.passkey]
//! self_registration = true
//! rp_id = "nagent.example.com"
//! rp_name = "nagent"
//! origins = ["https://nagent.example.com"]
//! ```

use std::path::Path;

use serde::Deserialize;

use crate::config::{ReasoningDefaultLevel, ReasoningModelCapability};

/// Root of the optional TOML configuration file.
///
/// Server-side knobs live under `[server]` (with sub-tables
/// `[server.limits]` and `[server.rate_limits]`); cross-cutting
/// concerns stay at the top level (`[llm]`, `[agents]`). Every field
/// is `Option<T>` so partial files are accepted. Unknown fields are
/// rejected via `deny_unknown_fields` so a typo never silently reverts
/// to a default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlConfig {
    #[serde(default)]
    pub server: Option<TomlServerConfig>,
    #[serde(default)]
    pub llm: Option<TomlLlmConfig>,
    /// Per-tool agent configuration. The `[agents]` table holds the
    /// master switches (`enabled`, `llm_max_tool_rounds`) and one
    /// sub-table per tool (`[agents.web_fetch]`, `[agents.get_weather]`).
    #[serde(default)]
    pub agents: Option<TomlAgentConfig>,
    /// Discussion-mode chat master switch. See [`crate::config::ChatConfig`].
    #[serde(default)]
    pub chat: Option<TomlChatConfig>,
    /// Authentication & user-identity knobs. See [`TomlAuthConfig`]
    /// and [`crate::config::AuthConfig`]. Compiled only when the
    /// `auth` cargo feature is enabled; the field is gated so a
    /// build without `auth` does not even parse the section.
    #[serde(default)]
    pub auth: Option<TomlAuthConfig>,
    /// Discussion-mode document-upload knobs. See
    /// [`TomlDocumentsConfig`] and [`crate::config::DocumentsConfig`].
    /// The section is always parsed (no cargo feature gate) so a
    /// build without the `documents` feature still surfaces typos in
    /// the section — the `documents` feature only controls the heavy
    /// deps (`pdf-extract` + `mime_guess`).
    #[serde(default)]
    pub documents: Option<TomlDocumentsConfig>,
    /// Blueprint pipeline knobs. See
    /// [`TomlBlueprintsConfig`] and [`crate::config::BlueprintsConfig`].
    #[serde(default)]
    pub blueprints: Option<TomlBlueprintsConfig>,
    /// Scheduler knobs. See
    /// [`TomlSchedulerConfig`] and [`crate::config::SchedulerConfig`].
    #[serde(default)]
    pub scheduler: Option<TomlSchedulerConfig>,
    /// Polling monitor knobs. See
    /// [`TomlMonitorsConfig`] and [`crate::config::MonitorsConfig`].
    #[serde(default)]
    pub monitors: Option<TomlMonitorsConfig>,
    /// Spec-first-loop knobs. See
    /// [`TomlSpecsConfig`] and [`crate::config::SpecsConfig`].
    #[serde(default)]
    pub specs: Option<TomlSpecsConfig>,
    /// PM3 memory consolidation knobs. See
    /// [`TomlConsolidationConfig`] and
    /// [`crate::config::ConsolidationConfig`].
    #[serde(default)]
    pub consolidation: Option<TomlConsolidationConfig>,
    /// Inbound webhook receiver knobs. See [`TomlWebhooksConfig`] and
    /// [`crate::config::WebhooksConfig`].
    #[serde(default)]
    pub webhooks: Option<TomlWebhooksConfig>,
    /// Outbound webhook delivery knobs (X13). See
    /// [`TomlOutboundWebhooksConfig`] and
    /// [`crate::config::OutboundWebhooksConfig`].
    #[serde(default)]
    pub outbound_webhooks: Option<TomlOutboundWebhooksConfig>,
    /// X OAuth 2.0 PKCE flow config. Top-level
    /// (not under `[auth.*]`) because the X flow is a per-user
    /// integration, not a nagent login backend. Always parsed so a
    /// build without the `x-agent` cargo feature still surfaces
    /// typos in the section.
    #[serde(default)]
    pub x_oauth: Option<TomlXOAuthConfig>,
    /// Shortcut OAuth 2.0 (agent-app install) flow config. Same
    /// top-level posture as `[x_oauth]`: a per-user integration, not
    /// a nagent login backend. Always parsed so a build without the
    /// `shortcut-api` cargo feature still surfaces typos in the
    /// section.
    #[serde(default)]
    pub shortcut_oauth: Option<TomlShortcutOAuthConfig>,
    #[serde(default)]
    pub voice: Option<TomlVoiceConfig>,
    #[serde(default)]
    pub sandboxes: Option<TomlSandboxesConfig>,
    /// `[skills]` — per-user LLM skills. Always
    /// parsed so a TOML typo surfaces at boot; the subsystem is wired
    /// when `skills.enabled = true` (default) AND auth is on.
    #[serde(default)]
    pub skills: Option<TomlSkillsConfig>,
    /// `[reminders]` — the L1 reminders + timers + activity-center
    /// subsystem. Always
    /// parsed so a TOML typo surfaces at boot; the subsystem is wired
    /// when `reminders.enabled = true` (default) AND the auth DB is
    /// reachable.
    #[serde(default)]
    pub reminders: Option<TomlRemindersConfig>,
    /// `[egress]` — outbound circuit-breaker knobs (AR1). Always
    /// parsed so a TOML typo surfaces at boot.
    #[serde(default)]
    pub egress: Option<TomlEgressConfig>,
}

/// `[voice]` section. Mirrors [`crate::config::VoiceConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlVoiceConfig {
    #[serde(default)]
    pub external: Option<TomlVoiceExternalConfig>,
}

/// `[voice.external]` section — how the server reaches the standalone
/// `nagent-voice-service` and mints the JWT the browser presents to
/// it. Mirrors [`crate::config::VoiceExternalConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlVoiceExternalConfig {
    /// Base URL of the voice service (`http://host:port`).
    pub url: Option<String>,
    /// WebSocket URL handed to the browser. Derived from `url`
    /// (`http`→`ws`, `https`→`wss`, bare origin gets `/ws`) when
    /// unset.
    pub ws_url: Option<String>,
    /// HTTP base URL handed to the browser. Defaults to `url`.
    pub http_url: Option<String>,
    /// HMAC-SHA256 shared secret, identical on both processes
    /// (`openssl rand -hex 32`). Never logged (AGENTS.md §6).
    pub shared_secret: Option<String>,
    /// JWT `aud` claim. Defaults to `nagent-voice`.
    pub token_audience: Option<String>,
    /// JWT lifetime in seconds. Defaults to 86400.
    pub token_ttl_seconds: Option<u64>,
    /// JWT `iss` claim. Defaults to `nagent-server`.
    pub issuer: Option<String>,
}

/// Server-side knobs grouped under `[server]`: the bind address plus
/// the nested sub-tables for HTTP transport guardrails
/// (`[server.limits]`), the per-IP LLM rate limit
/// (`[server.rate_limits]`), trusted proxies and allowed origins.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlServerConfig {
    pub bind_addr: Option<String>,
    #[serde(default)]
    pub limits: Option<TomlLimitsConfig>,
    #[serde(default)]
    pub rate_limits: Option<TomlRateLimitConfig>,
    #[serde(default)]
    pub trusted_proxies: Option<TomlTrustedProxiesConfig>,
    #[serde(default)]
    pub allowed_origins: Option<TomlAllowedOriginsConfig>,
}

/// LLM proxy knobs. Mirrors [`crate::config::LlmConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLlmConfig {
    pub enabled: Option<bool>,
    /// Upstream provider family (`ollama`, `openai-compatible`,
    /// `mistral`). Mirrors the `LLM_PROVIDER` env var; env wins when
    /// both are set. Unknown values fall back to the default
    /// (`ollama`) so a typo in the file never blocks boot — the env
    /// path is the strict one. Selects the `base_url` /
    /// `default_model` / `api_key` defaults when neither env nor TOML
    /// set them.
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    /// Display filter for the models the chat UI offers on the
    /// `internal` provider: the JSON string `"all"` or a JSON array of
    /// model ids. Mirrors the `LLM_VISIBLE_MODELS` env var; env wins
    /// when both are set. Display filter only — hidden models stay
    /// callable through `/v1/chat/completions` with an explicit
    /// `internal/<model>` full id.
    pub visible_models: Option<String>,
    pub api_key: Option<String>,
    /// Bearer key required on inbound `/v1/*` requests when
    /// `auth_mode = "bearer"`. Mirrors the `LLM_API_KEY` env var; env
    /// wins when both are set. Has no effect when `auth_mode` is
    /// `forward` or `disabled`.
    pub inbound_auth_key: Option<String>,
    /// Inbound auth mode (`bearer`, `forward`, `disabled`). Mirrors
    /// the `LLM_AUTH_MODE` env var; env wins when both are set.
    pub auth_mode: Option<String>,
    pub request_timeout_secs: Option<u64>,
    pub cors_allow_origins: Option<Vec<String>>,
    /// Server-default system prompt prepended to every
    /// `/v1/chat/completions` request. Mirrors the `LLM_SYSTEM_PROMPT`
    /// env var; env wins when both are set.
    pub system_prompt: Option<String>,
    /// Whether the browser is allowed to forward the user's
    /// approximate geolocation to the LLM. Mirrors the
    /// `LLM_ALLOW_USER_LOCATION` env var; env wins when both are set.
    /// Defaults to `true`.
    pub allow_user_location: Option<bool>,
    /// Whether the browser is allowed to forward the user's IANA
    /// timezone to the LLM. Mirrors the `LLM_ALLOW_USER_TIMEZONE`
    /// env var; env wins when both are set. Defaults to `true`.
    /// Independent from `allow_user_location`: an operator may
    /// forbid one without touching the other.
    pub allow_user_timezone: Option<bool>,
    /// Whether the proxy is allowed to inject the per-user reply-
    /// language system message (`USER_REPLY_LANGUAGE_MARKER`) when
    /// the authenticated user has set a non-default reply language.
    /// Mirrors the `LLM_ALLOW_USER_REPLY_LANGUAGE` env var; env
    /// wins when both are set. Defaults to `true`. Independent from
    /// the other two kill-switches: an operator may forbid one
    /// without touching the others.
    pub allow_user_reply_language: Option<bool>,
    /// Whether the proxy is allowed to inject the per-user long-term
    /// memory system message (`USER_MEMORIES_MARKER`) when the
    /// authenticated user has `memory_enabled = true`. Mirrors the
    /// `LLM_ALLOW_USER_MEMORY` env var; env wins when both are set.
    /// Defaults to `true`. Independent from the three other
    /// kill-switches: an operator may forbid one without touching
    /// the others.
    pub allow_user_memory: Option<bool>,
    /// Whether the proxy is allowed to inject the per-user Shortcut
    /// story-language system message (`USER_SHORTCUT_LANGUAGE_MARKER`)
    /// when the authenticated user has saved a non-`auto` `language`
    /// field on the `shortcut` integration. Mirrors the
    /// `LLM_ALLOW_USER_SHORTCUT_LANGUAGE` env var; env wins when both
    /// are set. Defaults to `true`. Independent from the four other
    /// kill-switches.
    pub allow_user_shortcut_language: Option<bool>,
    /// Whether the proxy may inject the per-user skills block
    /// (`USER_SKILLS_MARKER`) and wire the skills source. Mirrors
    /// `LLM_ALLOW_USER_SKILLS`; env wins when both are set. Defaults
    /// to `true`. Independent from the other kill-switches. Plan
    /// 1796053196518 phase 2.
    pub allow_user_skills: Option<bool>,
    /// Whether users may permanently allow a tool from the
    /// approval card ("Toujours autoriser") —
    /// the grant persists per-user in `tool_permissions` and skips
    /// the confirmation card across sessions and restarts. When
    /// `false`, the button is hidden, the sentinel degrades to a
    /// session-only override, the tool-loop bypass ignores the
    /// table, and the `/api/tool-permissions*` routes mount empty.
    /// Mirrors the `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS` env var;
    /// env wins when both are set. Defaults to `true`.
    pub allow_permanent_tool_permissions: Option<bool>,
    /// Maximum number of tool-call rounds a single user turn may
    /// trigger before the proxy bails out and surfaces an error
    /// bubble. Mirrors the `LLM_MAX_TOOL_ROUNDS` env var; env wins
    /// when both are set. Defaults to `64`. Defends against models
    /// that loop on a tool call; lower the cap for upstreams that
    /// show runaway behaviour.
    pub llm_max_tool_rounds: Option<u32>,
    /// Optional path of the tool-call debug log (JSONL). When set,
    /// the LLM proxy appends one JSON event per line for every
    /// tool-loop event (rounds, `tools=[]`, `search_tools` queries
    /// and hits, dispatches, results, guard trips). Mirrors the
    /// `LLM_TOOL_DEBUG_LOG_PATH` env var; env wins when both are
    /// set. Defaults to `None` = off. The file may contain user
    /// message content — treat it as sensitive, local-only.
    pub tool_debug_log_path: Option<String>,
    /// Per-string-field truncation cap (bytes) applied to logged
    /// arguments / payloads / message text. Mirrors
    /// `LLM_TOOL_DEBUG_MAX_FIELD_BYTES`. Defaults to `4096`.
    pub tool_debug_max_field_bytes: Option<u32>,
    /// Maximum number of auto-continue rounds appended when the
    /// upstream reasoning model hits `finish_reason: "length"`
    /// mid-reasoning. Mirrors the `LLM_MAX_AUTO_CONTINUES` env
    /// var; env wins when both are set. Defaults to `32`; set
    /// to `0` to disable. See `docs/llm-configuration.md` for
    /// the full contract.
    pub llm_max_auto_continues: Option<u32>,
    /// Optional per-response generation cap (in tokens) forwarded
    /// to the upstream as `options.num_predict`. Reasoners
    /// (deepseek-r1, qwen3.5 with thinking on, o1/o3) emit a
    /// long reasoning phase before any tool call; the Ollama
    /// default of `128` tokens cuts them off mid-thought and
    /// trips the `llm_max_auto_continues` heuristic into a loop.
    /// Setting this to `2048` or `4096` lets the model finish a
    /// single reasoning + tool-call round in one upstream
    /// request. Mirrors the `LLM_OLLAMA_NUM_PREDICT` env var;
    /// env wins when both are set. `None` (the default) leaves
    /// the upstream's `num_predict` untouched.
    /// **Ollama-specific**: the field name is forwarded under the
    /// `options.*` slot of the OpenAI-compatible
    /// `/v1/chat/completions` body. See
    /// `docs/llm-configuration.md` for the full contract.
    pub ollama_num_predict: Option<u32>,
    /// Optional context-window size forwarded to the upstream as
    /// `options.num_ctx`. Ollama defaults to a 2048-token context
    /// window, which truncates reasoning models mid-thought and
    /// trips the `llm_max_auto_continues` heuristic. Setting
    /// this to `32768` or `65536` lets the model finish a long
    /// reasoning + tool-call round in one upstream request.
    /// Mirrors the `LLM_OLLAMA_NUM_CTX` env var; env wins when
    /// both are set. `None` (the default) leaves the upstream's
    /// `num_ctx` untouched — deployments that already pin
    /// `num_ctx` via the Modelfile or `OLLAMA_CONTEXT_LENGTH`
    /// keep working without modification.
    /// **Ollama-specific**: the field name is forwarded under the
    /// `options.*` slot of the OpenAI-compatible
    /// `/v1/chat/completions` body. See
    /// `docs/llm-configuration.md` for the full contract.
    pub ollama_num_ctx: Option<u32>,
    /// Optional generic per-response generation cap (in tokens)
    /// forwarded as the top-level `max_tokens` field on non-Ollama
    /// providers (`provider != "ollama"`); on Ollama the
    /// `ollama_num_predict` knob keeps its `options.num_predict`
    /// spelling. Mirrors the `LLM_MAX_TOKENS` env var; env wins when
    /// both are set. When both `max_tokens` and `ollama_num_predict`
    /// are set on a non-Ollama provider, `max_tokens` wins.
    pub max_tokens: Option<u32>,
    /// Whether the chat header shows the context-usage pill
    /// (`ctx 12.4k / 32k · 38%`) fed by the `context_usage` SSE
    /// event. Mirrors the `LLM_CONTEXT_USAGE_IN_UI` env var; env wins
    /// when both are set. Defaults to `true`.
    pub context_usage_in_ui: Option<bool>,
    /// Whether the tool loop proactively compacts older history into a
    /// summary once a round lands at or above
    /// `auto_compact_threshold_pct` of the context window. Mirrors
    /// `LLM_AUTO_COMPACT`. Defaults to `true`.
    pub auto_compact: Option<bool>,
    /// Fill ratio (percent of the context window) that triggers a
    /// proactive compaction. Mirrors `LLM_AUTO_COMPACT_THRESHOLD_PCT`.
    /// Defaults to `70`.
    pub auto_compact_threshold_pct: Option<u32>,
    /// Token cap for the summary produced by a compaction call.
    /// Mirrors `LLM_COMPACT_SUMMARY_MAX_TOKENS`. Defaults to `2048`.
    pub compact_summary_max_tokens: Option<u32>,
    /// Per-model context-window sizes, keyed by exact model id or by
    /// prefix (so `qwen3.5:35b` matches `internal/qwen3.5:35b`).
    /// Consulted before probing the upstream. Mirrors
    /// `LLM_MODEL_CONTEXT_LENGTHS` (a JSON object) when that env var
    /// is set; env wins when both are set. Empty by default.
    #[serde(default)]
    pub model_context_lengths: std::collections::BTreeMap<String, u64>,
    /// Reasoning-capability map; mirrors `LLM_REASONING_MODELS` (a
    /// JSON array) when that env var is set; env wins when both are
    /// set. Empty by default.
    #[serde(default)]
    pub reasoning_models: Vec<ReasoningModelCapability>,
    /// Server-side default reasoning level for chat requests without
    /// a `reasoning` field; mirrors `LLM_REASONING_DEFAULT` when that
    /// env var is set; env wins when both are set. Defaults to `auto`.
    #[serde(default)]
    pub reasoning_default: Option<ReasoningDefaultLevel>,
    /// Number of most-recent conversation units kept verbatim when the
    /// history is shrunk or compacted. Mirrors
    /// `LLM_CONTEXT_KEEP_LAST_MESSAGES`. Defaults to `8`.
    pub context_keep_last_messages: Option<u32>,
    /// How many compact/shrink recovery attempts the tool loop makes
    /// after a `context_length_exceeded` 400 before giving up with the
    /// typed error. Mirrors `LLM_MAX_CONTEXT_RETRIES`. Defaults to `2`.
    pub max_context_retries: Option<u32>,
    /// Maximum number of history compactions per turn (proactive +
    /// reactive). Mirrors `LLM_MAX_COMPACTIONS_PER_TURN`. Defaults
    /// to `3`.
    pub max_compactions_per_turn: Option<u32>,
    /// Maximum retry attempts at round open on retryable upstream
    /// errors (5xx, 429, connection-level failures) before any token
    /// is streamed. Mirrors `LLM_MAX_RETRIES`. Defaults to `2`,
    /// clamped to `0..=5`. Mid-stream failures still fail the round.
    pub max_retries: Option<u32>,
    /// Base backoff between round-open retries in milliseconds;
    /// doubles each attempt. Mirrors `LLM_RETRY_BACKOFF_MS`. Defaults
    /// to `500`, clamped to `100..=10000`.
    pub retry_backoff_ms: Option<u64>,
    /// Whether oversized tool results are summarized for the model
    /// (full payload still streams to the UI). Mirrors
    /// `LLM_TOOL_PROMPT_SUMMARIZE`. Defaults to `true`.
    pub tool_prompt_summarize: Option<bool>,
    /// Char cap above which a tool result is summarized for the model.
    /// Mirrors `LLM_TOOL_PROMPT_MAX_CHARS`. Defaults to `8000`.
    pub tool_prompt_max_chars: Option<u32>,
    /// Fill ratio (percent) at which the `context_usage` SSE event
    /// suggests a compaction. Mirrors `LLM_CONTEXT_WARN_PCT`.
    /// Defaults to `80`.
    pub context_warn_pct: Option<u32>,
    /// Default model for `task_spawn` subtasks when neither the tool
    /// argument nor the user's Settings preference picks one.
    /// Mirrors `LLM_SUBTASK_MODEL`. Unset = inherit the parent turn's
    /// model.
    pub subtask_model: Option<String>,
    /// Glob patterns railing the models a subtask may run on, matched
    /// against the `provider/model` full id. Mirrors
    /// `LLM_SUBTASK_MODELS_ALLOWLIST`. Empty = no rail.
    pub subtask_models_allowlist: Option<Vec<String>>,
    /// Directory with additional `.md` system-prompt presets, merged
    /// with the embedded presets by `GET /api/prompt-presets`.
    /// Mirrors `LLM_PROMPT_PRESETS_DIR`. Unset = embedded presets only.
    pub prompt_presets_dir: Option<String>,
}

/// Agent master switches + per-tool sub-tables.
///
/// The tool sub-tables are keyed by the agent's `name()` (e.g.
/// `web_fetch`, `get_weather`) so the TOML schema matches what the LLM
/// sees on the wire — there's no extra mental mapping between the
/// configuration file and the registry.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAgentConfig {
    pub enabled: Option<bool>,
    #[serde(default)]
    pub web_fetch: Option<TomlWebFetchConfig>,
    #[serde(default)]
    pub get_weather: Option<TomlWeatherConfig>,
    #[serde(default)]
    pub unit_convert: Option<TomlUnitConvertConfig>,
    #[serde(default)]
    pub wikipedia: Option<TomlWikipediaConfig>,
    #[serde(default)]
    pub dictionary: Option<TomlDictionaryConfig>,
    #[serde(default)]
    pub stock: Option<TomlStockConfig>,
    #[serde(default)]
    pub read_document: Option<TomlReadDocumentConfig>,
    /// Deprecated, ignored. The `read_document` agent is now
    /// auto-registered whenever `[agents].enabled = true` AND
    /// `[documents].enabled = true` produced a document store at
    /// boot — the previous per-agent toggle was redundant. Kept
    /// as an `Option<bool>` so a config that still carries the
    /// legacy key parses cleanly; `merge_toml_agents` drops the
    /// value on the floor.
    #[serde(default)]
    pub read_document_enabled: Option<bool>,
    #[serde(default)]
    pub caldav: Option<TomlCalDavConfig>,
    /// Knobs for the `x_timeline` agent.
    /// Parsed into [`nagent_agents::XTimelineAgentConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot rather than
    /// silently dropping the section; the agent itself is only
    /// registered when the `x-agent` cargo feature is on.
    #[serde(default)]
    pub x_timeline: Option<TomlXTimelineConfig>,
    /// Knobs for the four `memory_*` agents.
    /// Parsed into [`nagent_agents::MemoryAgentConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot; the agents
    /// are only registered when the `memory-agent` cargo feature is
    /// on. The `[agents.memory]` sub-table holds the
    /// `recalled_top_k` cap (default `10`).
    #[serde(default)]
    pub memory: Option<TomlMemoryConfig>,
    /// Knobs for the IMAP/SMTP email agent family (plan
    /// 1791566269874). Mirrors [`crate::config::agents::EmailConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `email-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub email: Option<TomlEmailConfig>,
    /// Knobs for the ten read-only `github_*` agents (plan
    /// 1795597719368). Parsed into [`nagent_agents::GithubAgentConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `github-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub github: Option<TomlGithubConfig>,
    /// Knobs for the ten read-only `shortcut_*` agents (plan
    /// 1795597719369). Parsed into [`nagent_agents::ShortcutAgentConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `shortcut-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub shortcut: Option<TomlShortcutConfig>,
    /// Knobs for the `local_list_files` / `local_read_file`
    /// agents. Mirrors
    /// [`nagent_agents::LocalFsAgentConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot; the agents
    /// are only registered when the `local-fs-agent` cargo feature
    /// is on AND `allowed_roots` is non-empty.
    #[serde(default)]
    pub local_fs: Option<TomlLocalFsConfig>,
    /// Knobs for the `local_exec` agent.
    /// Mirrors [`nagent_agents::LocalExecAgentConfig`]. Parsed
    /// unconditionally; the agent is only registered when the
    /// `local-exec-agent` cargo feature is on (part of `all-agents`)
    /// AND `local_fs.allowed_roots` is non-empty (or `[sandboxes]` is
    /// enabled).
    #[serde(default)]
    pub local_exec: Option<TomlLocalExecConfig>,
    /// Knobs for the `mcp_*` agents — remote
    /// MCP servers projected into the registry. Mirrors
    /// [`nagent_agents::McpAgentConfig`]. Parsed unconditionally;
    /// registration only happens when the `mcp-agent` cargo feature
    /// is on.
    #[serde(default)]
    pub mcp: Option<TomlMcpConfig>,
    /// Operator egress policy for the `query_metrics` agent (HL13).
    /// Mirrors [`nagent_agents::MetricsAgentConfig`]. Parsed
    /// unconditionally; registration only happens when the
    /// `metrics-agent` cargo feature is on.
    #[serde(default)]
    pub metrics: Option<TomlMetricsConfig>,
}

/// `[agents.mcp]` — operator-level remote MCP servers + the global
/// knobs. Mirrors
/// [`nagent_agents::McpAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlMcpConfig {
    /// Operator-configured MCP servers (streamable-HTTP endpoints).
    /// Env `MCP_SERVERS` overrides with a JSON array of the same
    /// shape as `TomlMcpServer`.
    pub servers: Option<Vec<TomlMcpServer>>,
    /// Global hostname allowlist applied to every MCP connection.
    /// Empty = per-user MCP servers are refused (fail-closed); env
    /// `MCP_ALLOWLIST` (comma-separated).
    pub allowlist: Option<Vec<String>>,
    /// Allow MCP endpoints that resolve to public IPs when their
    /// host is not allowlisted. Env `MCP_ALLOW_PUBLIC`.
    pub allow_public: Option<bool>,
    /// Connect + initialize timeout per server, ms. Env
    /// `MCP_CONNECT_TIMEOUT_MS`.
    pub connect_timeout_ms: Option<u64>,
    /// Per `tools/call` timeout, ms. Env `MCP_CALL_TIMEOUT_MS`.
    pub call_timeout_ms: Option<u64>,
    /// TTL of the cached `tools/list` schema, seconds. Env
    /// `MCP_SCHEMA_CACHE_SECS`.
    pub schema_cache_secs: Option<u64>,
    /// Cap on one `tools/call` result payload, bytes. Env
    /// `MCP_MAX_OUTPUT_BYTES`.
    pub max_output_bytes: Option<usize>,
    /// Cap on the whole `tools/list` payload, bytes. Env
    /// `MCP_MAX_SCHEMA_BYTES`.
    pub max_schema_bytes: Option<usize>,
    /// Max MCP servers one user may register. Env
    /// `MCP_MAX_SERVERS_PER_USER`.
    pub max_servers_per_user: Option<usize>,
}

/// `[agents.metrics]` — operator egress policy for the
/// `query_metrics` agent (HL13). Mirrors
/// [`nagent_agents::MetricsAgentConfig`]. Endpoint URLs and mTLS
/// material are per-user vault config and deliberately have no
/// field here — the operator keeps policy only (decision §7-13).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlMetricsConfig {
    /// Operator-controlled hostname allowlist, unioned with each
    /// endpoint's own `host_allowlist` at query time. Empty +
    /// `allow_public = false` = per-user endpoints are refused
    /// (fail-closed, same posture as `[agents.mcp]`). Env
    /// `METRICS_ALLOWLIST` (comma-separated).
    pub allowlist: Option<Vec<String>>,
    /// Allow metrics endpoints that resolve to public IPs when
    /// their host is not allowlisted. Env `METRICS_ALLOW_PUBLIC`.
    pub allow_public: Option<bool>,
    /// Per-user cap on the `metrics.endpoints` blob length. Env
    /// `METRICS_MAX_ENDPOINTS`.
    pub max_endpoints: Option<usize>,
    /// Total request timeout per query, milliseconds. Env
    /// `METRICS_TIMEOUT_MS`.
    pub timeout_ms: Option<u64>,
    /// Cap on one query response body, bytes. Env
    /// `METRICS_MAX_RESPONSE_BYTES`.
    pub max_response_bytes: Option<usize>,
}

/// One entry of `[agents.mcp].servers[]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlMcpServer {
    /// Slug used in the agent-name prefix `mcp_<name>_…`.
    pub name: String,
    /// Streamable-HTTP endpoint URL.
    pub url: String,
    /// Name of the env var holding the bearer token (optional).
    /// The token is read once at config parse and never logged.
    pub token_env: Option<String>,
    /// When non-empty, only these MCP tools are registered.
    pub tool_allowlist: Option<Vec<String>>,
    /// Extra hostnames this server may be reached at, unioned with
    /// the global allowlist for the SSRF check.
    pub host_allowlist: Option<Vec<String>>,
    /// Env `MCP_SERVER_<NAME>_ENABLED`-style master switch; here a
    /// plain per-server flag, default true.
    pub enabled: Option<bool>,
}

/// Knobs for the `local_fs` agent family: the read-only `local_list_files` /
/// `local_read_file` tools plus the `local_write_file` /
/// `local_edit_file` write tools (behind the `local-write-agent`
/// cargo feature) — all sandboxed to `allowed_roots`. Mirrors
/// [`nagent_agents::LocalFsAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLocalFsConfig {
    /// Absolute paths the tools may access under. Empty = feature
    /// disabled. Env `LOCAL_FS_ALLOWED_ROOTS` (comma-separated).
    pub allowed_roots: Option<Vec<String>>,
    /// Cap on a single file's returned content (bytes). Env
    /// `LOCAL_FS_MAX_FILE_BYTES`.
    pub max_file_bytes: Option<usize>,
    /// Cap on the total content bytes per call. Env
    /// `LOCAL_FS_MAX_TOTAL_BYTES`.
    pub max_total_bytes: Option<usize>,
    /// Cap on the entries one listing returns. Env `LOCAL_FS_MAX_FILES`.
    pub max_files: Option<usize>,
    /// Follow symlinks whose target stays inside the root. Env
    /// `LOCAL_FS_FOLLOW_SYMLINKS`.
    pub follow_symlinks: Option<bool>,
    /// Cap on the content bytes one `local_write_file` call may
    /// write / one `local_edit_file` call may rewrite. Env
    /// `LOCAL_FS_MAX_WRITE_BYTES`.
    pub max_write_bytes: Option<usize>,
    /// Extra directory names/globs the recursive walkers
    /// (`local_list_files` / `local_find` / `local_grep`) always
    /// skip, on top of the auto-detected ones. Env
    /// `LOCAL_FS_SKIP_DIRS` (comma-separated).
    pub skip_dirs: Option<Vec<String>>,
    /// Auto-detect project build dirs while walking (`Cargo.toml` →
    /// `target`, `package.json` → `node_modules`, slash-less
    /// `.gitignore` patterns). Default `true`. Env
    /// `LOCAL_FS_DETECT_PROJECT_DIRS`.
    pub detect_project_dirs: Option<bool>,
}

/// `[sandboxes]` — per-user filesystem dev sandboxes (plan
/// 1796759253278). Mirrors [`crate::config::sandboxes::SandboxesConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSandboxesConfig {
    /// Master switch. Default `false`. Env `SANDBOXES_ENABLED`.
    pub enabled: Option<bool>,
    /// Operator-configured root under which every sandbox directory
    /// lives (`<base_dir>/<user_id>/<sandbox_id>`). REQUIRED when
    /// `enabled = true` — boot fails otherwise. Env
    /// `SANDBOXES_BASE_DIR`.
    pub base_dir: Option<String>,
    /// Per-user total disk quota across all of their sandboxes, bytes.
    /// Env `SANDBOXES_MAX_TOTAL_BYTES`. Default 50 GiB.
    pub max_total_bytes_per_user: Option<u64>,
    /// Bare program names `local_exec` may run inside an active
    /// sandbox (dev-large profile). Env `SANDBOXES_ALLOWED_COMMANDS`
    /// (comma-separated).
    pub allowed_commands: Option<Vec<String>>,
    /// Extra `git` write verbs allowed inside an active sandbox (on
    /// top of the read-only verbs). Env `SANDBOXES_GIT_WRITE_VERBS`
    /// (comma-separated).
    pub git_write_verbs: Option<Vec<String>>,
    /// Global lock for the write capability: `Some` overrides any
    /// per-user preference; `None` lets `user_preferences.sandbox_write`
    /// decide. Env `SANDBOXES_WRITE_ENABLED`.
    pub write_enabled: Option<bool>,
    /// Global lock for the exec capability, same semantics. Env
    /// `SANDBOXES_EXEC_ENABLED`.
    pub exec_enabled: Option<bool>,
    /// optional command the
    /// tool loop runs after a write round in a sandbox session (project
    /// test/lint) and feeds back as a bounded observation. Whitespace-
    /// split into argv (no shell); `argv[0]` must be in the effective
    /// `allowed_commands`. Env `SANDBOXES_VERIFY_COMMAND`.
    pub verify_command: Option<String>,
    /// `[sandboxes.git]` — knobs for the Sandboxes-tab GitHub clone
    /// (`POST /api/sandboxes/{id}/clone`).
    pub git: Option<TomlSandboxesGitConfig>,
}

/// `[skills]` — per-user LLM skills.
/// Mirrors [`crate::config::agents::SkillsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSkillsConfig {
    /// Master switch. Default `true` when auth is on. Env
    /// `SKILLS_ENABLED`.
    pub enabled: Option<bool>,
    /// Per-user skill row cap. Env `SKILLS_MAX_PER_USER`. Default 64.
    pub max_skills_per_user: Option<i64>,
    /// Per-skill body cap, bytes. Env `SKILLS_MAX_BODY_BYTES`.
    /// Default 32768.
    pub max_body_bytes: Option<usize>,
    /// Max skills listed in the injected block. Env
    /// `SKILLS_MAX_LISTED`. Default 8.
    pub max_listed: Option<usize>,
    /// Injected block byte cap. Env `SKILLS_MAX_BLOCK_BYTES`.
    /// Default 2048.
    pub max_block_bytes: Option<usize>,
}

/// `[sandboxes.git]` — GitHub clone from the Sandboxes tab (plan
/// 1796827409303). Mirrors
/// [`crate::config::sandboxes::SandboxesGitConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSandboxesGitConfig {
    /// Hosts the clone may fetch from (the clone URL is rebuilt
    /// server-side as `https://<host>/<owner>/<repo>.git`, so this
    /// list is the only way to steer the clone source). Entries may
    /// carry a port (`ghe.example.com:8443`). Default
    /// `["github.com"]`. Env `SANDBOXES_GIT_CLONE_HOSTS`
    /// (comma-separated).
    pub clone_hosts: Option<Vec<String>>,
    /// Per-clone timeout in milliseconds (the git child is killed on
    /// expiry). Env `SANDBOXES_GIT_CLONE_TIMEOUT_MS`. Default 120000.
    pub clone_timeout_ms: Option<u64>,
    /// Cap on captured stdout / stderr per stream of one clone.
    /// Env `SANDBOXES_GIT_MAX_CLONE_OUTPUT_BYTES`. Default 65536.
    pub max_clone_output_bytes: Option<usize>,
}

/// Knobs for the `local_exec` agent —
/// run one allowlisted command (argv array, no shell) inside the
/// `[agents.local_fs].allowed_roots` sandbox. Mirrors
/// [`nagent_agents::LocalExecAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLocalExecConfig {
    /// Bare program names the tool may exec. Env
    /// `LOCAL_EXEC_ALLOWED_COMMANDS` (comma-separated).
    pub allowed_commands: Option<Vec<String>>,
    /// Per-call timeout in milliseconds (child killed on expiry).
    /// Env `LOCAL_EXEC_TIMEOUT_MS`.
    pub timeout_ms: Option<u64>,
    /// Cap on captured stdout bytes and on stderr bytes per call.
    /// Env `LOCAL_EXEC_MAX_OUTPUT_BYTES`.
    pub max_output_bytes: Option<usize>,
    /// Bytes kept from the END of each over-cap output stream
    /// (head+tail rendering with a truncation marker). Env
    /// `LOCAL_EXEC_OUTPUT_TAIL_BYTES`. Default 16384.
    pub output_tail_bytes: Option<usize>,
    /// `git` write verbs granted outside a dev sandbox. Env
    /// `LOCAL_EXEC_GIT_WRITE_VERBS` (comma-separated). Unknown verbs
    /// are dropped at boot.
    pub git_write_verbs: Option<Vec<String>>,
}

/// Knobs for the `memory_*` agents.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlMemoryConfig {
    pub recalled_top_k: Option<usize>,
}

/// Sandbox and transfer knobs for the built-in `web_fetch` tool.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWebFetchConfig {
    pub allow_public: Option<bool>,
    pub allowlist: Option<Vec<String>>,
    pub max_bytes: Option<usize>,
    pub timeout_ms: Option<u64>,
    pub user_agent: Option<String>,
}

/// WeatherAPI.com credentials for the `get_weather` tool.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWeatherConfig {
    pub api_key: Option<String>,
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
}

/// Knobs for the `unit_convert` tool (no API key). Parsed into
/// [`nagent_agents::UnitConvertAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlUnitConvertConfig {
    pub timeout_ms: Option<u64>,
}

/// Knobs for the `wikipedia` tool (no API key, only `User-Agent`).
/// Parsed into [`nagent_agents::WikipediaAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWikipediaConfig {
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
    pub user_agent: Option<String>,
}

/// Knobs for the `dictionary` tool (no API key). Parsed into
/// [`nagent_agents::DictionaryAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlDictionaryConfig {
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
}

/// Knobs for the `get_stock` tool (anonymous; no API key). Mirrors
/// [`nagent_agents::StockAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlStockConfig {
    pub timeout_ms: Option<u64>,
    /// Twelve Data API key (operator-level). Env: `STOCK_API_KEY`.
    pub api_key: Option<String>,
    /// API base URL override (tests / proxies). Env: `STOCK_BASE_URL`.
    pub base_url: Option<String>,
    /// Client-side token-bucket budget (requests/minute).
    /// Env: `STOCK_REQUESTS_PER_MINUTE`.
    pub requests_per_minute: Option<u32>,
}

/// Knobs for the `read_document` tool. Mirrors
/// [`nagent_agents::ReadDocumentAgentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlReadDocumentConfig {
    pub timeout_ms: Option<u64>,
    pub max_extracted_chars: Option<usize>,
    pub max_pages_per_call: Option<u32>,
    pub max_page_chars_per_call: Option<usize>,
}

/// Knobs for the CalDAV plugin. Mirrors
/// [`nagent_agents::CalDavAgentConfig`]. The agents are only
/// registered when the `caldav-agent` cargo feature is on;
/// this struct is parsed unconditionally so a TOML typo
/// surfaces at boot rather than silently dropping the
/// section.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlCalDavConfig {
    pub timeout_ms: Option<u64>,
    pub allowlist: Option<Vec<String>>,
    pub max_events: Option<usize>,
    pub max_body_bytes: Option<usize>,
}

/// Knobs for the `x_timeline` agent. Mirrors
/// [`nagent_agents::XTimelineAgentConfig`]. Parsed unconditionally
/// so a TOML typo surfaces at boot; the agent itself is only
/// registered when the `x-agent` cargo feature is on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlXTimelineConfig {
    pub timeout_ms: Option<u64>,
    pub max_posts: Option<usize>,
    pub allowlist: Option<Vec<String>>,
    pub cache_ttl_secs: Option<u64>,
    pub base_url: Option<String>,
}

/// Knobs for the X OAuth 2.0 PKCE flow. Mirrors
/// [`crate::config::x_oauth::XOAuthConfig`]. Always parsed so a
/// TOML typo surfaces at boot; the actual routes are only
/// registered when the `x-agent` cargo feature is on AND
/// `client_id` is non-empty.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlXOAuthConfig {
    pub enabled: Option<bool>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_path: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub timeout_ms: Option<u64>,
}

/// Knobs for the Shortcut OAuth 2.0 agent-app install flow. Mirrors
/// [`crate::config::shortcut_oauth::ShortcutOAuthConfig`]. Always
/// parsed so a TOML typo surfaces at boot; the routes are only
/// registered when the `shortcut-api` cargo feature is on AND
/// `client_id` is non-empty AND `enabled = true`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlShortcutOAuthConfig {
    pub enabled: Option<bool>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_path: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub authorize_url: Option<String>,
    pub token_url: Option<String>,
    pub api_base_url: Option<String>,
    pub timeout_ms: Option<u64>,
}

/// Knobs for the IMAP/SMTP email agent family (plan
/// 1791566269874). Mirrors [`crate::config::agents::EmailConfig`].
/// Parsed unconditionally so a TOML typo surfaces at boot; the
/// agents are only registered when the `email-agent` cargo
/// feature is on.
///
/// The `imap_allowlist` and `smtp_allowlist` are split so
/// operators can dial the read and write postures
/// independently — see the module-level comment on
/// [`crate::config::agents::EmailConfig`] for the rationale.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlEmailConfig {
    pub timeout_ms: Option<u64>,
    pub imap_allowlist: Option<Vec<String>>,
    pub smtp_allowlist: Option<Vec<String>>,
    pub max_messages_per_call: Option<usize>,
    pub max_body_bytes: Option<usize>,
    pub max_attachment_bytes: Option<usize>,
    pub recipient_allowlist: Option<Vec<String>>,
    pub default_probe_helo: Option<String>,
    pub allow_cleartext_imap: Option<bool>,
    pub allow_cleartext_smtp: Option<bool>,
    pub strict_tls: Option<bool>,
}

/// Knobs for the twenty read-only `github_*` agents (plan
/// 1795597719368 + the nine project-analysis tools of plan
/// 1795894436141 §1). Mirrors
/// [`nagent_agents::GithubAgentConfig`]. Parsed
/// unconditionally so a TOML typo surfaces at boot; the agents
/// are only registered when the `github-agent` cargo feature is
/// on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlGithubConfig {
    pub timeout_ms: Option<u64>,
    pub max_items: Option<usize>,
    pub max_body_bytes: Option<usize>,
    pub cache_ttl_secs: Option<u64>,
    /// Persistent L2 cache TTL.
    /// Env `GITHUB_AGENT_CACHE_PERSIST_TTL_SECS`.
    pub cache_persist_ttl_secs: Option<u64>,
    pub allowlist: Option<Vec<String>>,
    pub base_url: Option<String>,
    /// Cap on named accounts in `github.accounts` (plan
    /// 1795793328177). Env `GITHUB_AGENT_MAX_ACCOUNTS`.
    pub max_accounts: Option<usize>,
    /// Bound on the `account: "all"` fan-out. Env
    /// `GITHUB_AGENT_AGGREGATE_CONCURRENCY`.
    pub aggregate_concurrency: Option<usize>,
    /// Cap on a single file's `patch` in the PR-files /
    /// commit-detail tools. Env `GITHUB_AGENT_MAX_PATCH_BYTES`.
    pub max_patch_bytes: Option<usize>,
    /// Cap on the whole PR diff text (`github_get_pr_diff`).
    /// Env `GITHUB_AGENT_MAX_DIFF_BYTES`.
    pub max_diff_bytes: Option<usize>,
    /// Cap on the entries returned by `github_get_repo_tree`.
    /// Env `GITHUB_AGENT_MAX_TREE_ENTRIES`.
    pub max_tree_entries: Option<usize>,
    /// Max pages fetched by the paginated tools
    /// (`github_get_pr_files`). Env `GITHUB_AGENT_MAX_FILES_PAGES`.
    pub max_files_pages: Option<usize>,
}

/// Knobs for the ten read-only `shortcut_*` agents (plan
/// 1795597719369). Mirrors
/// [`nagent_agents::ShortcutAgentConfig`]. Parsed
/// unconditionally so a TOML typo surfaces at boot; the agents
/// are only registered when the `shortcut-agent` cargo feature
/// is on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlShortcutConfig {
    pub timeout_ms: Option<u64>,
    pub max_items: Option<usize>,
    pub max_body_bytes: Option<usize>,
    pub cache_ttl_secs: Option<u64>,
    pub allowlist: Option<Vec<String>>,
    pub base_url: Option<String>,
    pub backlog_query: Option<String>,
}

/// HTTP transport guardrails (S-1). Mirrors
/// [`crate::config::LimitsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLimitsConfig {
    /// Per-request timeout for non-streaming routes, in milliseconds.
    /// Mirrors `REQUEST_TIMEOUT_MS`; env wins when both are set.
    pub request_timeout_ms: Option<u64>,
    /// Maximum size of a single HTTP request body, in bytes.
    /// Mirrors `BODY_LIMIT_BYTES`; env wins when both are set.
    pub body_limit_bytes: Option<usize>,
}

/// Per-IP rate-limit knobs. Mirrors [`crate::config::RateLimitConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlRateLimitConfig {
    pub llm_per_min: Option<u32>,
    pub webhooks_per_min: Option<u32>,
}

/// `[egress]` — outbound circuit-breaker knobs (AR1). Mirrors
/// [`crate::config::EgressConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlEgressConfig {
    /// Master switch for the per-host circuit breaker. Mirrors
    /// `EGRESS_CIRCUIT_BREAKER_ENABLED`; env wins when both are set.
    /// Defaults to `true`.
    pub circuit_breaker_enabled: Option<bool>,
    /// Consecutive service failures (transport / DNS / 5xx) that trip
    /// the breaker open for one host. Mirrors
    /// `EGRESS_CIRCUIT_BREAKER_FAILURE_THRESHOLD`; env wins when both
    /// are set. Defaults to `5`, floored at `1`.
    pub circuit_breaker_failure_threshold: Option<u64>,
    /// Cooldown before an open circuit admits a half-open probe, in
    /// seconds. Mirrors `EGRESS_CIRCUIT_BREAKER_COOLDOWN_SECS`; env
    /// wins when both are set. Defaults to `30`.
    pub circuit_breaker_cooldown_secs: Option<u64>,
}

fn merge_toml_egress(
    earlier: Option<&TomlEgressConfig>,
    later: Option<&TomlEgressConfig>,
) -> Option<TomlEgressConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlEgressConfig {
            circuit_breaker_enabled: l.circuit_breaker_enabled.or(e.circuit_breaker_enabled),
            circuit_breaker_failure_threshold: l
                .circuit_breaker_failure_threshold
                .or(e.circuit_breaker_failure_threshold),
            circuit_breaker_cooldown_secs: l
                .circuit_breaker_cooldown_secs
                .or(e.circuit_breaker_cooldown_secs),
        }),
    }
}

/// `Origin` / `Host` allow-list (plan S-2). Mirrors
/// [`crate::config::AllowedOriginsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAllowedOriginsConfig {
    /// Operator-supplied allow-list (`scheme://host[:port]`).
    /// Mirrors `NAGENT_ALLOWED_ORIGINS`; env wins when both are
    /// set. Empty by default — the runtime derives the allow-list
    /// from `[server].bind_addr` so the historical dev workflow
    /// (loopback bind, no config) keeps working.
    pub origins: Option<Vec<String>>,
}

/// Trusted-proxy knobs
///
/// When the server sits behind a reverse proxy (ingress-nginx,
/// Caddy, an AWS ALB, …) every TCP connection peers from the
/// proxy's IP — putting every client in the same rate-limit
/// bucket. Setting `cidr` to the proxy's IP range lets the
/// resolver honour the `X-Forwarded-For` header for those peers,
/// while leaving it untouched (and unspoofable) for direct
/// connections.
///
/// Mirrors [`crate::config::TrustedProxiesConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlTrustedProxiesConfig {
    /// Comma-separated list of CIDR ranges the server treats as
    /// trusted proxies. Empty (the default) means the server
    /// never trusts `X-Forwarded-For`, which is the safe
    /// choice for a directly-exposed deployment.
    ///
    /// Examples:
    /// - `10.0.0.0/8,172.16.0.0/12,192.168.0.0/16` (RFC1918 — typical k8s pod CIDR)
    /// - `127.0.0.1/32` (local sidecar)
    pub cidr: Option<String>,
    /// When `true`, requests from loopback addresses bypass the
    /// rate-limit buckets entirely (the historical dev default).
    /// Set `false` in production to remove the bypass — the
    /// per-IP keying is then applied even for local callers.
    /// Defaults to `true` so the existing dev workflow does not
    /// change; boot emits a `WARN` when `loopback_bypass = true`
    /// and the bind address is non-loopback, because that
    /// combination is almost always a misconfiguration.
    pub loopback_bypass: Option<bool>,
}

/// Discussion-mode chat knobs. Mirrors [`crate::config::ChatConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlChatConfig {
    pub enabled: Option<bool>,
}

/// Authentication & user-identity knobs. Mirrors
/// [`crate::config::AuthConfig`]. Master switch + backend list +
/// per-backend sub-tables. Compiled only when the `auth` cargo
/// feature is enabled so the binary without auth does not have to
/// drag `serde` defaults through TOML parsing on every request.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthConfig {
    /// Master switch. When `false`, the auth routes are not
    /// registered and `RequireAuth` stays off — the server keeps
    /// the single-user trust boundary.
    pub enabled: Option<bool>,
    /// Subset of enabled backends (`local`, `oidc`, `passkey`).
    pub backends: Option<Vec<String>>,
    /// Public origin used for OIDC/Passkey origin + cookie security.
    pub public_url: Option<String>,
    /// Session absolute TTL in days. Range `1..=90`.
    pub session_ttl_days: Option<u32>,
    /// CSRF token header name.
    pub csrf_header: Option<String>,
    /// DB sub-table. Required when `enabled = true`.
    #[serde(default)]
    pub db: Option<TomlAuthDbConfig>,
    /// Password backend knobs (argon2id + registration gate).
    #[serde(default)]
    pub password: Option<TomlAuthPasswordConfig>,
    /// OIDC backend knobs.
    #[serde(default)]
    pub oidc: Option<TomlAuthOidcConfig>,
    /// Passkey (WebAuthn) backend knobs.
    #[serde(default)]
    pub passkey: Option<TomlAuthPasskeyConfig>,
    /// Per-user credentials vault knobs. Required when
    /// `auth.enabled = true` AND at least one agent is registered.
    #[serde(default)]
    pub credentials: Option<TomlAuthCredentialsConfig>,
}

/// Per-user credentials vault knobs. Mirrors
/// [`crate::config::AuthCredentialsConfig`].
///
/// The AES-256-GCM key is held in plaintext inside `[auth.credentials].key`
/// (64 hex chars / 32 raw bytes). Operators who want to keep the
/// secret out of disk should mount the TOML file from an encrypted
/// volume (k8s `Secret` via `subPath`, Vault Agent, …); the
/// configuration shape itself does not force plaintext storage on
/// disk.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthCredentialsConfig {
    /// 64 hex chars = 32 bytes (AES-256-GCM). Required when
    /// `auth.enabled = true` AND at least one agent is registered.
    /// Generate once with `openssl rand -hex 32` and paste the
    /// value here.
    pub key: Option<String>,
}

/// DB connection knobs for the auth store. Mirrors
/// [`crate::config::AuthDbConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthDbConfig {
    /// `"sqlite"` or `"postgres"`. Required when `auth.enabled = true`.
    pub backend: Option<String>,
    /// Connection URL (e.g. `sqlite://./data/auth.db?mode=rwc` or
    /// `postgres://user:pwd@host/db`).
    pub url: Option<String>,
    /// Maximum simultaneous connections. Defaults to 16.
    pub max_connections: Option<u32>,
    /// When `true` (default), the server runs `migrate up` against
    /// the auth DB at boot. Operators who want full control over the
    /// schema lifecycle can flip this to `false` and run
    /// `stt-server migrate up` manually before each boot.
    pub auto_migrate: Option<bool>,
}

/// Password backend (argon2id) knobs. Mirrors
/// [`crate::config::AuthPasswordConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthPasswordConfig {
    pub argon2_memory_kib: Option<u32>,
    pub argon2_iterations: Option<u32>,
    pub argon2_parallelism: Option<u32>,
    pub min_password_length: Option<usize>,
    /// When `true`, any logged-in user can POST to
    /// `/api/auth/password/register` to create a new local account.
    pub allow_registration: Option<bool>,
    /// Max concurrent argon2 hash/verify operations on the blocking
    /// pool (plan R1a). `None` = half the host cores.
    pub hash_concurrency: Option<usize>,
}

/// OIDC backend knobs. Mirrors [`crate::config::AuthOidcConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthOidcConfig {
    pub auto_provision: Option<bool>,
    pub issuer: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub required_groups: Option<Vec<String>>,
    pub role_claim: Option<String>,
}

/// Passkey (WebAuthn) backend knobs. Mirrors
/// [`crate::config::AuthPasskeyConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlAuthPasskeyConfig {
    pub self_registration: Option<bool>,
    /// WebAuthn `rp_id` (no scheme, no port — e.g. `nagent.example.com`).
    pub rp_id: Option<String>,
    pub rp_name: Option<String>,
    /// Origins allowed for WebAuthn ceremonies — must include the
    /// scheme + port (e.g. `https://nagent.example.com`).
    pub origins: Option<Vec<String>>,
}

impl TomlConfig {
    /// Read and parse a TOML config file.
    ///
    /// Missing file is reported as `ConfigFileError::Io` with the OS
    /// error (typically `NotFound`) so the operator sees the exact path
    /// that failed. A parse error carries the underlying
    /// `tomx::de::Error` formatted string, which already includes a
    /// line + column marker for fast debugging.
    pub fn from_file(path: &Path) -> Result<Self, ConfigFileError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigFileError::Io(path.display().to_string(), e.to_string()))?;
        toml::from_str(&text)
            .map_err(|e| ConfigFileError::Parse(path.display().to_string(), e.to_string()))
    }
}

/// Knobs for the optional document-upload subsystem. Mirrors
/// [`crate::config::DocumentsConfig`]. Always parsed (no cargo
/// feature gate on the schema) so a build without `pdf-extract` still
/// surfaces typos at boot — the `documents` feature only controls
/// the heavy PDF parsing dep.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlDocumentsConfig {
    pub enabled: Option<bool>,
    /// Directory where uploaded files are staged on disk.
    pub cache_dir: Option<String>,
    pub max_file_size_bytes: Option<usize>,
    pub max_extracted_chars: Option<usize>,
    pub max_docs_per_session: Option<u32>,
    /// Hard cap on the number of pages one range-mode
    /// `read_document` call may return (default 20).
    pub max_pages_per_call: Option<u32>,
    /// Hard cap on the total characters one range-mode read may
    /// return (default 20_000).
    pub max_page_chars_per_call: Option<usize>,
    pub pdf_extract_timeout_secs: Option<u64>,
    /// Max concurrent PDF extracts on the bounded blocking pool
    /// (plan R1b). `None` = half the host cores.
    pub pdf_extract_concurrency: Option<usize>,
    pub purge_interval_hours: Option<u64>,
    pub default_ttl_days: Option<u32>,
    /// Hard cap on one uploaded image in bytes (X14 multimodal
    /// input); stricter than `max_file_size_bytes` for image
    /// uploads. `DOCS_MAX_IMAGE_BYTES` env wins. Defaults to 10 MiB.
    pub max_image_bytes: Option<usize>,
    /// Image MIME types accepted for multimodal upload (X14).
    /// `DOCS_ALLOWED_IMAGE_TYPES` (comma-separated) env wins.
    /// Defaults to png / jpeg / webp / gif.
    pub allowed_image_types: Option<Vec<String>>,
}

/// `[blueprints]` TOML section. See
/// [`crate::config::BlueprintsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlBlueprintsConfig {
    pub enabled: Option<bool>,
    pub max_nodes: Option<usize>,
    pub max_graph_bytes: Option<usize>,
    pub max_template_bytes: Option<usize>,
    pub max_text_bytes: Option<usize>,
    pub max_node_output_bytes: Option<usize>,
    /// Nodes executed concurrently inside one dependency wave of a run
    /// (`1` = strictly sequential).
    pub max_parallel_nodes: Option<usize>,
    pub max_run_result_bytes: Option<usize>,
    pub max_run_seconds: Option<u64>,
    pub max_concurrent_runs_per_user: Option<usize>,
    pub max_runs_per_blueprint: Option<i64>,
    /// Persisted run events kept per run; `BLUEPRINTS_MAX_EVENTS_PER_RUN` env wins.
    pub max_events_per_run: Option<i64>,
    /// Per-artifact body cap in `run_artifacts` (same plan);
    /// `BLUEPRINTS_MAX_ARTIFACT_BYTES` env wins.
    pub max_artifact_bytes: Option<usize>,
    /// v2 allowlist of agents callable as `tool.<agent>` nodes
    /// ; `BLUEPRINTS_TOOL_AGENTS` env wins.
    pub tool_agents: Option<Vec<String>>,
    /// Automatic self-review pass after a successful run (HL7);
    /// `BLUEPRINTS_SELF_REVIEW_ENABLED` env wins. Defaults to `false`
    /// (opt-in).
    pub self_review_enabled: Option<bool>,
}

/// `[scheduler]` TOML section. See
/// [`crate::config::SchedulerConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSchedulerConfig {
    pub enabled: Option<bool>,
    pub tick_secs: Option<u64>,
    pub min_interval_minutes: Option<u64>,
    pub max_schedules_per_user: Option<i64>,
    pub background_run_slots: Option<usize>,
    pub max_due_per_tick: Option<i64>,
}

fn merge_toml_scheduler(
    earlier: Option<&TomlSchedulerConfig>,
    later: Option<&TomlSchedulerConfig>,
) -> Option<TomlSchedulerConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSchedulerConfig {
            enabled: l.enabled.or(e.enabled),
            tick_secs: l.tick_secs.or(e.tick_secs),
            min_interval_minutes: l.min_interval_minutes.or(e.min_interval_minutes),
            max_schedules_per_user: l.max_schedules_per_user.or(e.max_schedules_per_user),
            background_run_slots: l.background_run_slots.or(e.background_run_slots),
            max_due_per_tick: l.max_due_per_tick.or(e.max_due_per_tick),
        }),
    }
}

/// `[consolidation]` TOML section (PM3 memory consolidation); the
/// runtime counterpart is
/// [`crate::config::ConsolidationConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlConsolidationConfig {
    pub enabled: Option<bool>,
    pub interval_hours: Option<u64>,
    pub llm_adjudication: Option<bool>,
    pub max_memories_per_user: Option<usize>,
}

fn merge_toml_consolidation(
    earlier: Option<&TomlConsolidationConfig>,
    later: Option<&TomlConsolidationConfig>,
) -> Option<TomlConsolidationConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlConsolidationConfig {
            enabled: l.enabled.or(e.enabled),
            interval_hours: l.interval_hours.or(e.interval_hours),
            llm_adjudication: l.llm_adjudication.or(e.llm_adjudication),
            max_memories_per_user: l.max_memories_per_user.or(e.max_memories_per_user),
        }),
    }
}

/// `[webhooks]` TOML section.
/// See [`crate::config::WebhooksConfig`]. The `github_secret` is the
/// HMAC secret configured on the GitHub webhook — it is operator-level,
/// never a user credential, and never logged (AGENTS.md §6).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWebhooksConfig {
    pub enabled: Option<bool>,
    pub max_body_bytes: Option<usize>,
    pub github_secret: Option<String>,
    pub drain_enabled: Option<bool>,
    pub drain_tick_secs: Option<u64>,
    pub drain_batch: Option<i64>,
    pub drain_run_slots: Option<usize>,
    pub drain_stale_secs: Option<i64>,
    pub drain_max_age_hours: Option<i64>,
    pub max_bindings_per_user: Option<i64>,
}

fn merge_toml_webhooks(
    earlier: Option<&TomlWebhooksConfig>,
    later: Option<&TomlWebhooksConfig>,
) -> Option<TomlWebhooksConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlWebhooksConfig {
            enabled: l.enabled.or(e.enabled),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            github_secret: l.github_secret.clone().or(e.github_secret.clone()),
            drain_enabled: l.drain_enabled.or(e.drain_enabled),
            drain_tick_secs: l.drain_tick_secs.or(e.drain_tick_secs),
            drain_batch: l.drain_batch.or(e.drain_batch),
            drain_run_slots: l.drain_run_slots.or(e.drain_run_slots),
            drain_stale_secs: l.drain_stale_secs.or(e.drain_stale_secs),
            drain_max_age_hours: l.drain_max_age_hours.or(e.drain_max_age_hours),
            max_bindings_per_user: l.max_bindings_per_user.or(e.max_bindings_per_user),
        }),
    }
}

/// `[outbound_webhooks]` TOML section — per-user outbound delivery
/// targets (X13). See [`crate::config::OutboundWebhooksConfig`]. The
/// `allowlist` is the operator's egress guard: empty = no delivery at
/// all (fail-closed).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlOutboundWebhooksConfig {
    pub enabled: Option<bool>,
    pub max_targets_per_user: Option<i64>,
    pub timeout_secs: Option<u64>,
    pub max_response_bytes: Option<usize>,
    pub max_retries: Option<u32>,
    pub retry_backoff_ms: Option<u64>,
    pub allowlist: Option<Vec<String>>,
}

fn merge_toml_outbound_webhooks(
    earlier: Option<&TomlOutboundWebhooksConfig>,
    later: Option<&TomlOutboundWebhooksConfig>,
) -> Option<TomlOutboundWebhooksConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlOutboundWebhooksConfig {
            enabled: l.enabled.or(e.enabled),
            max_targets_per_user: l.max_targets_per_user.or(e.max_targets_per_user),
            timeout_secs: l.timeout_secs.or(e.timeout_secs),
            max_response_bytes: l.max_response_bytes.or(e.max_response_bytes),
            max_retries: l.max_retries.or(e.max_retries),
            retry_backoff_ms: l.retry_backoff_ms.or(e.retry_backoff_ms),
            allowlist: l.allowlist.clone().or(e.allowlist.clone()),
        }),
    }
}

/// `[monitors]` TOML section. See
/// [`crate::config::MonitorsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlMonitorsConfig {
    pub enabled: Option<bool>,
    pub tick_secs: Option<u64>,
    pub min_interval_secs: Option<i64>,
    pub max_per_user: Option<i64>,
    pub max_due_per_tick: Option<i64>,
    pub run_slots: Option<usize>,
}

fn merge_toml_monitors(
    earlier: Option<&TomlMonitorsConfig>,
    later: Option<&TomlMonitorsConfig>,
) -> Option<TomlMonitorsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlMonitorsConfig {
            enabled: l.enabled.or(e.enabled),
            tick_secs: l.tick_secs.or(e.tick_secs),
            min_interval_secs: l.min_interval_secs.or(e.min_interval_secs),
            max_per_user: l.max_per_user.or(e.max_per_user),
            max_due_per_tick: l.max_due_per_tick.or(e.max_due_per_tick),
            run_slots: l.run_slots.or(e.run_slots),
        }),
    }
}

/// `[specs]` TOML section. See
/// [`crate::config::SpecsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSpecsConfig {
    pub enabled: Option<bool>,
    pub max_body_bytes: Option<usize>,
    pub max_specs_per_user: Option<i64>,
}

fn merge_toml_specs(
    earlier: Option<&TomlSpecsConfig>,
    later: Option<&TomlSpecsConfig>,
) -> Option<TomlSpecsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSpecsConfig {
            enabled: l.enabled.or(e.enabled),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            max_specs_per_user: l.max_specs_per_user.or(e.max_specs_per_user),
        }),
    }
}

fn merge_toml_blueprints(
    earlier: Option<&TomlBlueprintsConfig>,
    later: Option<&TomlBlueprintsConfig>,
) -> Option<TomlBlueprintsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlBlueprintsConfig {
            enabled: l.enabled.or(e.enabled),
            max_nodes: l.max_nodes.or(e.max_nodes),
            max_graph_bytes: l.max_graph_bytes.or(e.max_graph_bytes),
            max_template_bytes: l.max_template_bytes.or(e.max_template_bytes),
            max_text_bytes: l.max_text_bytes.or(e.max_text_bytes),
            max_node_output_bytes: l.max_node_output_bytes.or(e.max_node_output_bytes),
            max_parallel_nodes: l.max_parallel_nodes.or(e.max_parallel_nodes),
            max_run_result_bytes: l.max_run_result_bytes.or(e.max_run_result_bytes),
            max_run_seconds: l.max_run_seconds.or(e.max_run_seconds),
            max_concurrent_runs_per_user: l
                .max_concurrent_runs_per_user
                .or(e.max_concurrent_runs_per_user),
            max_runs_per_blueprint: l.max_runs_per_blueprint.or(e.max_runs_per_blueprint),
            max_events_per_run: l.max_events_per_run.or(e.max_events_per_run),
            max_artifact_bytes: l.max_artifact_bytes.or(e.max_artifact_bytes),
            tool_agents: l.tool_agents.clone().or(e.tool_agents.clone()),
            self_review_enabled: l.self_review_enabled.or(e.self_review_enabled),
        }),
    }
}

/// Errors produced when reading or parsing a TOML config file.
#[derive(Debug, thiserror::Error)]
pub enum ConfigFileError {
    /// `std::fs::read_to_string` failed (missing file, permission
    /// denied, etc.). The path is included so the operator knows which
    /// file the binary tried to open.
    #[error("could not read config file {0}: {1}")]
    Io(String, String),
    /// The TOML syntax was invalid or contained an unknown field.
    /// The error string carries the line/column marker from `toml`.
    #[error("invalid config file {0}: {1}")]
    Parse(String, String),
}

/// Merge two [`TomlConfig`] overlays: every `Some` field of `later`
/// wins over `earlier`, `None` fields fall through. Used to layer
/// `/etc/nagent/config.toml` under the XDG user config so the user
/// file acts as a per-user override on top of the system defaults.
///
/// Sub-tables (`[server]`, `[server.limits]`, `[server.rate_limits]`,
/// `[llm]`, `[agents]`, `[agents.web_fetch]`, `[agents.get_weather]`)
/// are merged recursively with the same semantics — a `Some` inside a
/// later sub-table overrides only that specific field, leaving sibling
/// fields from the earlier config untouched.
pub fn merge_toml_configs(earlier: &TomlConfig, later: &TomlConfig) -> TomlConfig {
    TomlConfig {
        server: merge_toml_server(earlier.server.as_ref(), later.server.as_ref()),
        llm: merge_toml_llm(earlier.llm.as_ref(), later.llm.as_ref()),
        agents: merge_toml_agents(earlier.agents.as_ref(), later.agents.as_ref()),
        chat: merge_toml_chat(earlier.chat.as_ref(), later.chat.as_ref()),
        auth: merge_toml_auth(earlier.auth.as_ref(), later.auth.as_ref()),
        documents: merge_toml_documents(earlier.documents.as_ref(), later.documents.as_ref()),
        blueprints: merge_toml_blueprints(earlier.blueprints.as_ref(), later.blueprints.as_ref()),
        scheduler: merge_toml_scheduler(earlier.scheduler.as_ref(), later.scheduler.as_ref()),
        monitors: merge_toml_monitors(earlier.monitors.as_ref(), later.monitors.as_ref()),
        specs: merge_toml_specs(earlier.specs.as_ref(), later.specs.as_ref()),
        consolidation: merge_toml_consolidation(
            earlier.consolidation.as_ref(),
            later.consolidation.as_ref(),
        ),
        webhooks: merge_toml_webhooks(earlier.webhooks.as_ref(), later.webhooks.as_ref()),
        outbound_webhooks: merge_toml_outbound_webhooks(
            earlier.outbound_webhooks.as_ref(),
            later.outbound_webhooks.as_ref(),
        ),
        x_oauth: merge_toml_x_oauth(earlier.x_oauth.as_ref(), later.x_oauth.as_ref()),
        shortcut_oauth: merge_toml_shortcut_oauth(
            earlier.shortcut_oauth.as_ref(),
            later.shortcut_oauth.as_ref(),
        ),
        voice: merge_toml_voice(earlier.voice.as_ref(), later.voice.as_ref()),
        sandboxes: merge_toml_sandboxes(earlier.sandboxes.as_ref(), later.sandboxes.as_ref()),
        skills: merge_toml_skills(earlier.skills.as_ref(), later.skills.as_ref()),
        reminders: merge_toml_reminders(earlier.reminders.as_ref(), later.reminders.as_ref()),
        egress: merge_toml_egress(earlier.egress.as_ref(), later.egress.as_ref()),
    }
}

fn merge_toml_skills(
    earlier: Option<&TomlSkillsConfig>,
    later: Option<&TomlSkillsConfig>,
) -> Option<TomlSkillsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSkillsConfig {
            enabled: l.enabled.or(e.enabled),
            max_skills_per_user: l.max_skills_per_user.or(e.max_skills_per_user),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            max_listed: l.max_listed.or(e.max_listed),
            max_block_bytes: l.max_block_bytes.or(e.max_block_bytes),
        }),
    }
}

/// `[reminders]` TOML section. See
/// [`crate::config::RemindersConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlRemindersConfig {
    pub enabled: Option<bool>,
    pub tick_secs: Option<u64>,
    pub max_due_per_tick: Option<i64>,
    pub max_pending_per_user: Option<i64>,
    pub max_timers_per_user: Option<i64>,
}

fn merge_toml_reminders(
    earlier: Option<&TomlRemindersConfig>,
    later: Option<&TomlRemindersConfig>,
) -> Option<TomlRemindersConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlRemindersConfig {
            enabled: l.enabled.or(e.enabled),
            tick_secs: l.tick_secs.or(e.tick_secs),
            max_due_per_tick: l.max_due_per_tick.or(e.max_due_per_tick),
            max_pending_per_user: l.max_pending_per_user.or(e.max_pending_per_user),
            max_timers_per_user: l.max_timers_per_user.or(e.max_timers_per_user),
        }),
    }
}

fn merge_toml_sandboxes(
    earlier: Option<&TomlSandboxesConfig>,
    later: Option<&TomlSandboxesConfig>,
) -> Option<TomlSandboxesConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSandboxesConfig {
            enabled: l.enabled.or(e.enabled),
            base_dir: l.base_dir.clone().or_else(|| e.base_dir.clone()),
            max_total_bytes_per_user: l.max_total_bytes_per_user.or(e.max_total_bytes_per_user),
            allowed_commands: l
                .allowed_commands
                .clone()
                .or_else(|| e.allowed_commands.clone()),
            git_write_verbs: l
                .git_write_verbs
                .clone()
                .or_else(|| e.git_write_verbs.clone()),
            write_enabled: l.write_enabled.or(e.write_enabled),
            exec_enabled: l.exec_enabled.or(e.exec_enabled),
            verify_command: l
                .verify_command
                .clone()
                .or_else(|| e.verify_command.clone()),
            git: merge_toml_sandboxes_git(e.git.as_ref(), l.git.as_ref()),
        }),
    }
}

fn merge_toml_sandboxes_git(
    earlier: Option<&TomlSandboxesGitConfig>,
    later: Option<&TomlSandboxesGitConfig>,
) -> Option<TomlSandboxesGitConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSandboxesGitConfig {
            clone_hosts: l.clone_hosts.clone().or_else(|| e.clone_hosts.clone()),
            clone_timeout_ms: l.clone_timeout_ms.or(e.clone_timeout_ms),
            max_clone_output_bytes: l.max_clone_output_bytes.or(e.max_clone_output_bytes),
        }),
    }
}

fn merge_toml_voice(
    earlier: Option<&TomlVoiceConfig>,
    later: Option<&TomlVoiceConfig>,
) -> Option<TomlVoiceConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlVoiceConfig {
            external: merge_toml_voice_external(e.external.as_ref(), l.external.as_ref()),
        }),
    }
}

fn merge_toml_voice_external(
    earlier: Option<&TomlVoiceExternalConfig>,
    later: Option<&TomlVoiceExternalConfig>,
) -> Option<TomlVoiceExternalConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlVoiceExternalConfig {
            url: l.url.clone().or_else(|| e.url.clone()),
            ws_url: l.ws_url.clone().or_else(|| e.ws_url.clone()),
            http_url: l.http_url.clone().or_else(|| e.http_url.clone()),
            shared_secret: l.shared_secret.clone().or_else(|| e.shared_secret.clone()),
            token_audience: l
                .token_audience
                .clone()
                .or_else(|| e.token_audience.clone()),
            token_ttl_seconds: l.token_ttl_seconds.or(e.token_ttl_seconds),
            issuer: l.issuer.clone().or_else(|| e.issuer.clone()),
        }),
    }
}

fn merge_toml_documents(
    earlier: Option<&TomlDocumentsConfig>,
    later: Option<&TomlDocumentsConfig>,
) -> Option<TomlDocumentsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlDocumentsConfig {
            enabled: l.enabled.or(e.enabled),
            cache_dir: l.cache_dir.clone().or_else(|| e.cache_dir.clone()),
            max_file_size_bytes: l.max_file_size_bytes.or(e.max_file_size_bytes),
            max_extracted_chars: l.max_extracted_chars.or(e.max_extracted_chars),
            max_docs_per_session: l.max_docs_per_session.or(e.max_docs_per_session),
            max_pages_per_call: l.max_pages_per_call.or(e.max_pages_per_call),
            max_page_chars_per_call: l.max_page_chars_per_call.or(e.max_page_chars_per_call),
            pdf_extract_timeout_secs: l.pdf_extract_timeout_secs.or(e.pdf_extract_timeout_secs),
            pdf_extract_concurrency: l.pdf_extract_concurrency.or(e.pdf_extract_concurrency),
            purge_interval_hours: l.purge_interval_hours.or(e.purge_interval_hours),
            default_ttl_days: l.default_ttl_days.or(e.default_ttl_days),
            max_image_bytes: l.max_image_bytes.or(e.max_image_bytes),
            allowed_image_types: l
                .allowed_image_types
                .clone()
                .or(e.allowed_image_types.clone()),
        }),
    }
}

fn merge_toml_server(
    earlier: Option<&TomlServerConfig>,
    later: Option<&TomlServerConfig>,
) -> Option<TomlServerConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlServerConfig {
            bind_addr: l.bind_addr.clone().or_else(|| e.bind_addr.clone()),
            limits: merge_toml_limits(e.limits.as_ref(), l.limits.as_ref()),
            rate_limits: merge_toml_rate_limits(e.rate_limits.as_ref(), l.rate_limits.as_ref()),
            trusted_proxies: merge_toml_trusted_proxies(
                e.trusted_proxies.as_ref(),
                l.trusted_proxies.as_ref(),
            ),
            allowed_origins: merge_toml_allowed_origins(
                e.allowed_origins.as_ref(),
                l.allowed_origins.as_ref(),
            ),
        }),
    }
}

fn merge_toml_allowed_origins(
    earlier: Option<&TomlAllowedOriginsConfig>,
    later: Option<&TomlAllowedOriginsConfig>,
) -> Option<TomlAllowedOriginsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAllowedOriginsConfig {
            origins: l.origins.clone().or_else(|| e.origins.clone()),
        }),
    }
}

fn merge_toml_trusted_proxies(
    earlier: Option<&TomlTrustedProxiesConfig>,
    later: Option<&TomlTrustedProxiesConfig>,
) -> Option<TomlTrustedProxiesConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlTrustedProxiesConfig {
            cidr: l.cidr.clone().or_else(|| e.cidr.clone()),
            loopback_bypass: l.loopback_bypass.or(e.loopback_bypass),
        }),
    }
}

fn merge_toml_limits(
    earlier: Option<&TomlLimitsConfig>,
    later: Option<&TomlLimitsConfig>,
) -> Option<TomlLimitsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlLimitsConfig {
            request_timeout_ms: l.request_timeout_ms.or(e.request_timeout_ms),
            body_limit_bytes: l.body_limit_bytes.or(e.body_limit_bytes),
        }),
    }
}

fn merge_toml_rate_limits(
    earlier: Option<&TomlRateLimitConfig>,
    later: Option<&TomlRateLimitConfig>,
) -> Option<TomlRateLimitConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlRateLimitConfig {
            llm_per_min: l.llm_per_min.or(e.llm_per_min),
            webhooks_per_min: l.webhooks_per_min.or(e.webhooks_per_min),
        }),
    }
}

fn merge_toml_llm(
    earlier: Option<&TomlLlmConfig>,
    later: Option<&TomlLlmConfig>,
) -> Option<TomlLlmConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlLlmConfig {
            enabled: l.enabled.or(e.enabled),
            provider: l.provider.clone().or_else(|| e.provider.clone()),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
            default_model: l.default_model.clone().or_else(|| e.default_model.clone()),
            visible_models: l
                .visible_models
                .clone()
                .or_else(|| e.visible_models.clone()),
            api_key: l.api_key.clone().or_else(|| e.api_key.clone()),
            inbound_auth_key: l
                .inbound_auth_key
                .clone()
                .or_else(|| e.inbound_auth_key.clone()),
            auth_mode: l.auth_mode.clone().or_else(|| e.auth_mode.clone()),
            request_timeout_secs: l.request_timeout_secs.or(e.request_timeout_secs),
            cors_allow_origins: l
                .cors_allow_origins
                .clone()
                .or_else(|| e.cors_allow_origins.clone()),
            system_prompt: l.system_prompt.clone().or_else(|| e.system_prompt.clone()),
            allow_user_location: l.allow_user_location.or(e.allow_user_location),
            allow_user_timezone: l.allow_user_timezone.or(e.allow_user_timezone),
            allow_user_reply_language: l.allow_user_reply_language.or(e.allow_user_reply_language),
            allow_user_memory: l.allow_user_memory.or(e.allow_user_memory),
            allow_user_shortcut_language: l
                .allow_user_shortcut_language
                .or(e.allow_user_shortcut_language),
            allow_user_skills: l.allow_user_skills.or(e.allow_user_skills),
            allow_permanent_tool_permissions: l
                .allow_permanent_tool_permissions
                .or(e.allow_permanent_tool_permissions),
            llm_max_tool_rounds: l.llm_max_tool_rounds.or(e.llm_max_tool_rounds),
            tool_debug_log_path: l
                .tool_debug_log_path
                .clone()
                .or_else(|| e.tool_debug_log_path.clone()),
            tool_debug_max_field_bytes: l
                .tool_debug_max_field_bytes
                .or(e.tool_debug_max_field_bytes),
            llm_max_auto_continues: l.llm_max_auto_continues.or(e.llm_max_auto_continues),
            ollama_num_predict: l.ollama_num_predict.or(e.ollama_num_predict),
            ollama_num_ctx: l.ollama_num_ctx.or(e.ollama_num_ctx),
            max_tokens: l.max_tokens.or(e.max_tokens),
            context_usage_in_ui: l.context_usage_in_ui.or(e.context_usage_in_ui),
            auto_compact: l.auto_compact.or(e.auto_compact),
            auto_compact_threshold_pct: l
                .auto_compact_threshold_pct
                .or(e.auto_compact_threshold_pct),
            compact_summary_max_tokens: l
                .compact_summary_max_tokens
                .or(e.compact_summary_max_tokens),
            model_context_lengths: if l.model_context_lengths.is_empty() {
                e.model_context_lengths.clone()
            } else {
                l.model_context_lengths.clone()
            },
            reasoning_models: if l.reasoning_models.is_empty() {
                e.reasoning_models.clone()
            } else {
                l.reasoning_models.clone()
            },
            reasoning_default: l.reasoning_default.or(e.reasoning_default),
            context_keep_last_messages: l
                .context_keep_last_messages
                .or(e.context_keep_last_messages),
            max_context_retries: l.max_context_retries.or(e.max_context_retries),
            max_compactions_per_turn: l.max_compactions_per_turn.or(e.max_compactions_per_turn),
            max_retries: l.max_retries.or(e.max_retries),
            retry_backoff_ms: l.retry_backoff_ms.or(e.retry_backoff_ms),
            tool_prompt_summarize: l.tool_prompt_summarize.or(e.tool_prompt_summarize),
            tool_prompt_max_chars: l.tool_prompt_max_chars.or(e.tool_prompt_max_chars),
            context_warn_pct: l.context_warn_pct.or(e.context_warn_pct),
            subtask_model: l.subtask_model.clone().or_else(|| e.subtask_model.clone()),
            subtask_models_allowlist: l
                .subtask_models_allowlist
                .clone()
                .or_else(|| e.subtask_models_allowlist.clone()),
            prompt_presets_dir: l
                .prompt_presets_dir
                .clone()
                .or_else(|| e.prompt_presets_dir.clone()),
        }),
    }
}

fn merge_toml_agents(
    earlier: Option<&TomlAgentConfig>,
    later: Option<&TomlAgentConfig>,
) -> Option<TomlAgentConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAgentConfig {
            enabled: l.enabled.or(e.enabled),
            web_fetch: merge_toml_web_fetch(e.web_fetch.as_ref(), l.web_fetch.as_ref()),
            get_weather: merge_toml_weather(e.get_weather.as_ref(), l.get_weather.as_ref()),
            unit_convert: merge_toml_unit_convert(e.unit_convert.as_ref(), l.unit_convert.as_ref()),
            wikipedia: merge_toml_wikipedia(e.wikipedia.as_ref(), l.wikipedia.as_ref()),
            dictionary: merge_toml_dictionary(e.dictionary.as_ref(), l.dictionary.as_ref()),
            stock: merge_toml_stock(e.stock.as_ref(), l.stock.as_ref()),
            read_document: merge_toml_read_document(
                e.read_document.as_ref(),
                l.read_document.as_ref(),
            ),
            // `read_document_enabled` is intentionally dropped
            // here. The legacy `Option<bool>` field above stays
            // for backward-compat (so a TOML that still carries
            // the key parses), but the runtime config no longer
            // reads it. We set `None` rather than merging so
            // the field carries no information across reloads.
            read_document_enabled: None,
            caldav: merge_toml_caldav(e.caldav.as_ref(), l.caldav.as_ref()),
            x_timeline: merge_toml_x_timeline(e.x_timeline.as_ref(), l.x_timeline.as_ref()),
            memory: merge_toml_memory(e.memory.as_ref(), l.memory.as_ref()),
            email: merge_toml_email(e.email.as_ref(), l.email.as_ref()),
            github: merge_toml_github(e.github.as_ref(), l.github.as_ref()),
            shortcut: merge_toml_shortcut(e.shortcut.as_ref(), l.shortcut.as_ref()),
            local_fs: merge_toml_local_fs(e.local_fs.as_ref(), l.local_fs.as_ref()),
            local_exec: merge_toml_local_exec(e.local_exec.as_ref(), l.local_exec.as_ref()),
            mcp: merge_toml_mcp(e.mcp.as_ref(), l.mcp.as_ref()),
            metrics: merge_toml_metrics(e.metrics.as_ref(), l.metrics.as_ref()),
        }),
    }
}

fn merge_toml_metrics(
    earlier: Option<&TomlMetricsConfig>,
    later: Option<&TomlMetricsConfig>,
) -> Option<TomlMetricsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlMetricsConfig {
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            allow_public: l.allow_public.or(e.allow_public),
            max_endpoints: l.max_endpoints.or(e.max_endpoints),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_response_bytes: l.max_response_bytes.or(e.max_response_bytes),
        }),
    }
}

fn merge_toml_mcp(
    earlier: Option<&TomlMcpConfig>,
    later: Option<&TomlMcpConfig>,
) -> Option<TomlMcpConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlMcpConfig {
            servers: l.servers.clone().or_else(|| e.servers.clone()),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            allow_public: l.allow_public.or(e.allow_public),
            connect_timeout_ms: l.connect_timeout_ms.or(e.connect_timeout_ms),
            call_timeout_ms: l.call_timeout_ms.or(e.call_timeout_ms),
            schema_cache_secs: l.schema_cache_secs.or(e.schema_cache_secs),
            max_output_bytes: l.max_output_bytes.or(e.max_output_bytes),
            max_schema_bytes: l.max_schema_bytes.or(e.max_schema_bytes),
            max_servers_per_user: l.max_servers_per_user.or(e.max_servers_per_user),
        }),
    }
}

fn merge_toml_github(
    earlier: Option<&TomlGithubConfig>,
    later: Option<&TomlGithubConfig>,
) -> Option<TomlGithubConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlGithubConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_items: l.max_items.or(e.max_items),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            cache_ttl_secs: l.cache_ttl_secs.or(e.cache_ttl_secs),
            cache_persist_ttl_secs: l.cache_persist_ttl_secs.or(e.cache_persist_ttl_secs),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
            max_accounts: l.max_accounts.or(e.max_accounts),
            aggregate_concurrency: l.aggregate_concurrency.or(e.aggregate_concurrency),
            max_patch_bytes: l.max_patch_bytes.or(e.max_patch_bytes),
            max_diff_bytes: l.max_diff_bytes.or(e.max_diff_bytes),
            max_tree_entries: l.max_tree_entries.or(e.max_tree_entries),
            max_files_pages: l.max_files_pages.or(e.max_files_pages),
        }),
    }
}

fn merge_toml_shortcut(
    earlier: Option<&TomlShortcutConfig>,
    later: Option<&TomlShortcutConfig>,
) -> Option<TomlShortcutConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlShortcutConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_items: l.max_items.or(e.max_items),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            cache_ttl_secs: l.cache_ttl_secs.or(e.cache_ttl_secs),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
            backlog_query: l.backlog_query.clone().or_else(|| e.backlog_query.clone()),
        }),
    }
}

fn merge_toml_memory(
    earlier: Option<&TomlMemoryConfig>,
    later: Option<&TomlMemoryConfig>,
) -> Option<TomlMemoryConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlMemoryConfig {
            recalled_top_k: l.recalled_top_k.or(e.recalled_top_k),
        }),
    }
}

fn merge_toml_local_fs(
    earlier: Option<&TomlLocalFsConfig>,
    later: Option<&TomlLocalFsConfig>,
) -> Option<TomlLocalFsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlLocalFsConfig {
            allowed_roots: l.allowed_roots.clone().or_else(|| e.allowed_roots.clone()),
            max_file_bytes: l.max_file_bytes.or(e.max_file_bytes),
            max_total_bytes: l.max_total_bytes.or(e.max_total_bytes),
            max_files: l.max_files.or(e.max_files),
            follow_symlinks: l.follow_symlinks.or(e.follow_symlinks),
            max_write_bytes: l.max_write_bytes.or(e.max_write_bytes),
            skip_dirs: l.skip_dirs.clone().or_else(|| e.skip_dirs.clone()),
            detect_project_dirs: l.detect_project_dirs.or(e.detect_project_dirs),
        }),
    }
}

fn merge_toml_local_exec(
    earlier: Option<&TomlLocalExecConfig>,
    later: Option<&TomlLocalExecConfig>,
) -> Option<TomlLocalExecConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlLocalExecConfig {
            allowed_commands: l
                .allowed_commands
                .clone()
                .or_else(|| e.allowed_commands.clone()),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_output_bytes: l.max_output_bytes.or(e.max_output_bytes),
            output_tail_bytes: l.output_tail_bytes.or(e.output_tail_bytes),
            git_write_verbs: l
                .git_write_verbs
                .clone()
                .or_else(|| e.git_write_verbs.clone()),
        }),
    }
}

fn merge_toml_email(
    earlier: Option<&TomlEmailConfig>,
    later: Option<&TomlEmailConfig>,
) -> Option<TomlEmailConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlEmailConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            imap_allowlist: l
                .imap_allowlist
                .clone()
                .or_else(|| e.imap_allowlist.clone()),
            smtp_allowlist: l
                .smtp_allowlist
                .clone()
                .or_else(|| e.smtp_allowlist.clone()),
            max_messages_per_call: l.max_messages_per_call.or(e.max_messages_per_call),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
            max_attachment_bytes: l.max_attachment_bytes.or(e.max_attachment_bytes),
            recipient_allowlist: l
                .recipient_allowlist
                .clone()
                .or_else(|| e.recipient_allowlist.clone()),
            default_probe_helo: l
                .default_probe_helo
                .clone()
                .or_else(|| e.default_probe_helo.clone()),
            allow_cleartext_imap: l.allow_cleartext_imap.or(e.allow_cleartext_imap),
            allow_cleartext_smtp: l.allow_cleartext_smtp.or(e.allow_cleartext_smtp),
            strict_tls: l.strict_tls.or(e.strict_tls),
        }),
    }
}

fn merge_toml_web_fetch(
    earlier: Option<&TomlWebFetchConfig>,
    later: Option<&TomlWebFetchConfig>,
) -> Option<TomlWebFetchConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlWebFetchConfig {
            allow_public: l.allow_public.or(e.allow_public),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            max_bytes: l.max_bytes.or(e.max_bytes),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            user_agent: l.user_agent.clone().or_else(|| e.user_agent.clone()),
        }),
    }
}

fn merge_toml_weather(
    earlier: Option<&TomlWeatherConfig>,
    later: Option<&TomlWeatherConfig>,
) -> Option<TomlWeatherConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlWeatherConfig {
            api_key: l.api_key.clone().or_else(|| e.api_key.clone()),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
        }),
    }
}

fn merge_toml_unit_convert(
    earlier: Option<&TomlUnitConvertConfig>,
    later: Option<&TomlUnitConvertConfig>,
) -> Option<TomlUnitConvertConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlUnitConvertConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
        }),
    }
}

fn merge_toml_wikipedia(
    earlier: Option<&TomlWikipediaConfig>,
    later: Option<&TomlWikipediaConfig>,
) -> Option<TomlWikipediaConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlWikipediaConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
            user_agent: l.user_agent.clone().or_else(|| e.user_agent.clone()),
        }),
    }
}

fn merge_toml_dictionary(
    earlier: Option<&TomlDictionaryConfig>,
    later: Option<&TomlDictionaryConfig>,
) -> Option<TomlDictionaryConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlDictionaryConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
        }),
    }
}

fn merge_toml_stock(
    earlier: Option<&TomlStockConfig>,
    later: Option<&TomlStockConfig>,
) -> Option<TomlStockConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlStockConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            api_key: l.api_key.clone().or_else(|| e.api_key.clone()),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
            requests_per_minute: l.requests_per_minute.or(e.requests_per_minute),
        }),
    }
}

fn merge_toml_read_document(
    earlier: Option<&TomlReadDocumentConfig>,
    later: Option<&TomlReadDocumentConfig>,
) -> Option<TomlReadDocumentConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlReadDocumentConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_extracted_chars: l.max_extracted_chars.or(e.max_extracted_chars),
            max_pages_per_call: l.max_pages_per_call.or(e.max_pages_per_call),
            max_page_chars_per_call: l.max_page_chars_per_call.or(e.max_page_chars_per_call),
        }),
    }
}

fn merge_toml_caldav(
    earlier: Option<&TomlCalDavConfig>,
    later: Option<&TomlCalDavConfig>,
) -> Option<TomlCalDavConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlCalDavConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            max_events: l.max_events.or(e.max_events),
            max_body_bytes: l.max_body_bytes.or(e.max_body_bytes),
        }),
    }
}

fn merge_toml_x_timeline(
    earlier: Option<&TomlXTimelineConfig>,
    later: Option<&TomlXTimelineConfig>,
) -> Option<TomlXTimelineConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlXTimelineConfig {
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
            max_posts: l.max_posts.or(e.max_posts),
            allowlist: l.allowlist.clone().or_else(|| e.allowlist.clone()),
            cache_ttl_secs: l.cache_ttl_secs.or(e.cache_ttl_secs),
            base_url: l.base_url.clone().or_else(|| e.base_url.clone()),
        }),
    }
}

fn merge_toml_x_oauth(
    earlier: Option<&TomlXOAuthConfig>,
    later: Option<&TomlXOAuthConfig>,
) -> Option<TomlXOAuthConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlXOAuthConfig {
            enabled: l.enabled.or(e.enabled),
            client_id: l.client_id.clone().or_else(|| e.client_id.clone()),
            client_secret: l.client_secret.clone().or_else(|| e.client_secret.clone()),
            redirect_path: l.redirect_path.clone().or_else(|| e.redirect_path.clone()),
            scopes: l.scopes.clone().or_else(|| e.scopes.clone()),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
        }),
    }
}

fn merge_toml_shortcut_oauth(
    earlier: Option<&TomlShortcutOAuthConfig>,
    later: Option<&TomlShortcutOAuthConfig>,
) -> Option<TomlShortcutOAuthConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlShortcutOAuthConfig {
            enabled: l.enabled.or(e.enabled),
            client_id: l.client_id.clone().or_else(|| e.client_id.clone()),
            client_secret: l.client_secret.clone().or_else(|| e.client_secret.clone()),
            redirect_path: l.redirect_path.clone().or_else(|| e.redirect_path.clone()),
            scopes: l.scopes.clone().or_else(|| e.scopes.clone()),
            authorize_url: l.authorize_url.clone().or_else(|| e.authorize_url.clone()),
            token_url: l.token_url.clone().or_else(|| e.token_url.clone()),
            api_base_url: l.api_base_url.clone().or_else(|| e.api_base_url.clone()),
            timeout_ms: l.timeout_ms.or(e.timeout_ms),
        }),
    }
}

fn merge_toml_chat(
    earlier: Option<&TomlChatConfig>,
    later: Option<&TomlChatConfig>,
) -> Option<TomlChatConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlChatConfig {
            enabled: l.enabled.or(e.enabled),
        }),
    }
}

fn merge_toml_auth(
    earlier: Option<&TomlAuthConfig>,
    later: Option<&TomlAuthConfig>,
) -> Option<TomlAuthConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthConfig {
            enabled: l.enabled.or(e.enabled),
            backends: l.backends.clone().or_else(|| e.backends.clone()),
            public_url: l.public_url.clone().or_else(|| e.public_url.clone()),
            session_ttl_days: l.session_ttl_days.or(e.session_ttl_days),
            csrf_header: l.csrf_header.clone().or_else(|| e.csrf_header.clone()),
            db: merge_toml_auth_db(e.db.as_ref(), l.db.as_ref()),
            password: merge_toml_auth_password(e.password.as_ref(), l.password.as_ref()),
            oidc: merge_toml_auth_oidc(e.oidc.as_ref(), l.oidc.as_ref()),
            passkey: merge_toml_auth_passkey(e.passkey.as_ref(), l.passkey.as_ref()),
            credentials: merge_toml_auth_credentials(
                e.credentials.as_ref(),
                l.credentials.as_ref(),
            ),
        }),
    }
}

fn merge_toml_auth_credentials(
    earlier: Option<&TomlAuthCredentialsConfig>,
    later: Option<&TomlAuthCredentialsConfig>,
) -> Option<TomlAuthCredentialsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthCredentialsConfig {
            key: l.key.clone().or_else(|| e.key.clone()),
        }),
    }
}

fn merge_toml_auth_db(
    earlier: Option<&TomlAuthDbConfig>,
    later: Option<&TomlAuthDbConfig>,
) -> Option<TomlAuthDbConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthDbConfig {
            backend: l.backend.clone().or_else(|| e.backend.clone()),
            url: l.url.clone().or_else(|| e.url.clone()),
            max_connections: l.max_connections.or(e.max_connections),
            auto_migrate: l.auto_migrate.or(e.auto_migrate),
        }),
    }
}

fn merge_toml_auth_password(
    earlier: Option<&TomlAuthPasswordConfig>,
    later: Option<&TomlAuthPasswordConfig>,
) -> Option<TomlAuthPasswordConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthPasswordConfig {
            argon2_memory_kib: l.argon2_memory_kib.or(e.argon2_memory_kib),
            argon2_iterations: l.argon2_iterations.or(e.argon2_iterations),
            argon2_parallelism: l.argon2_parallelism.or(e.argon2_parallelism),
            min_password_length: l.min_password_length.or(e.min_password_length),
            allow_registration: l.allow_registration.or(e.allow_registration),
            hash_concurrency: l.hash_concurrency.or(e.hash_concurrency),
        }),
    }
}

fn merge_toml_auth_oidc(
    earlier: Option<&TomlAuthOidcConfig>,
    later: Option<&TomlAuthOidcConfig>,
) -> Option<TomlAuthOidcConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthOidcConfig {
            auto_provision: l.auto_provision.or(e.auto_provision),
            issuer: l.issuer.clone().or_else(|| e.issuer.clone()),
            client_id: l.client_id.clone().or_else(|| e.client_id.clone()),
            client_secret: l.client_secret.clone().or_else(|| e.client_secret.clone()),
            scopes: l.scopes.clone().or_else(|| e.scopes.clone()),
            required_groups: l
                .required_groups
                .clone()
                .or_else(|| e.required_groups.clone()),
            role_claim: l.role_claim.clone().or_else(|| e.role_claim.clone()),
        }),
    }
}

fn merge_toml_auth_passkey(
    earlier: Option<&TomlAuthPasskeyConfig>,
    later: Option<&TomlAuthPasskeyConfig>,
) -> Option<TomlAuthPasskeyConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlAuthPasskeyConfig {
            self_registration: l.self_registration.or(e.self_registration),
            rp_id: l.rp_id.clone().or_else(|| e.rp_id.clone()),
            rp_name: l.rp_name.clone().or_else(|| e.rp_name.clone()),
            origins: l.origins.clone().or_else(|| e.origins.clone()),
        }),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod github_config_tests;

#[cfg(test)]
mod shortcut_config_tests;
