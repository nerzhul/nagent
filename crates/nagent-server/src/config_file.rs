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
//! max_queue = 32
//! session_idle_timeout_ms = 30_000
//! infer_timeout_ms = 30_000
//!
//! # WebSocket frame limits + HTTP transport guardrails (S-1)
//! [server.limits]
//! max_audio_frame_samples = 480_000
//! required_sample_rate = 16_000
//! max_language_hint_bytes = 16
//! request_timeout_ms = 30_000        # TimeoutLayer on non-streaming routes
//! body_limit_bytes = 2_097_152       # DefaultBodyLimit on /v1/* and /api/*
//! ws_max_concurrent = 1024           # global WS upgrade cap
//! ws_max_per_ip = 16                 # per-IP WS upgrade cap
//!
//! # Rate limits (per source IP)
//! [server.rate_limits]
//! stt_per_min = 120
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
//! # WebSocket STT pipeline. The heavy STT knobs (model path,
//! # queue size, idle timeout, …) used to live under `[server]`
//! # but they belong to the same subsystem as the runtime
//! # `enabled` master switch, so they now share the `[stt]`
//! # section. `whisper_model_path` is required when
//! # `enabled = true` (env: `WHISPER_MODEL_PATH`).
//! [stt]
//! enabled = true
//! whisper_model_path = "/models/ggml-base.bin"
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
//! # Text-to-speech (Piper ONNX, local). See README and
//! # scripts/download-piper-voices.sh for voice acquisition.
//! [tts]
//! enabled = false
//! model_dir = "./models/piper"
//! voice_en = "en_US-lessac-medium"
//! voice_fr = "fr_FR-upmc-medium"
//! default_lang = "en"
//! length_scale = 1.0
//! noise_scale = 0.667
//! noise_w = 0.8
//! max_input_chars = 2000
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
    /// WebSocket STT pipeline master switch. The heavy STT knobs
    /// (model path, queue size, idle timeout, …) keep living under
    /// `[server]`; this section only carries the runtime `enabled`
    /// flag mirrored by `STT_ENABLED`. See [`crate::config::SttConfig`].
    #[serde(default)]
    pub stt: Option<TomlSttConfig>,
    /// Discussion-mode chat master switch. See [`crate::config::ChatConfig`].
    #[serde(default)]
    pub chat: Option<TomlChatConfig>,
    /// Local Piper TTS engine knobs. See [`crate::config::TtsConfig`].
    #[serde(default)]
    pub tts: Option<TomlTtsConfig>,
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
    /// Blueprint pipeline knobs (plan 1796228370881). See
    /// [`TomlBlueprintsConfig`] and [`crate::config::BlueprintsConfig`].
    #[serde(default)]
    pub blueprints: Option<TomlBlueprintsConfig>,
    /// X OAuth 2.0 PKCE flow config (plan 1790695073418). Top-level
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
}

/// Server-side knobs grouped under `[server]`.
///
/// Includes the bind address, queue sizes, timeouts, and the two
/// nested sub-tables for inbound WS frame limits
/// (`[server.limits]`) and per-IP rate limits
/// (`[server.rate_limits]`). The STT-specific knobs
/// (`whisper_model_path`, …) live under `[stt]` since they belong
/// to the same subsystem as the runtime `enabled` master switch.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlServerConfig {
    pub bind_addr: Option<String>,
    pub max_queue: Option<usize>,
    pub session_idle_timeout_ms: Option<u64>,
    pub infer_timeout_ms: Option<u64>,
    /// Operator override for the inference worker pool size. When unset,
    /// the server picks a default from the backend's [`stt_core::BackendInfo`].
    pub inference_workers: Option<usize>,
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
    /// `internal/<model>` full id (plan 1796220971384).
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
    /// the others (plan 1791267136806, §1.5).
    pub allow_user_memory: Option<bool>,
    /// Whether the proxy is allowed to inject the per-user Shortcut
    /// story-language system message (`USER_SHORTCUT_LANGUAGE_MARKER`)
    /// when the authenticated user has saved a non-`auto` `language`
    /// field on the `shortcut` integration. Mirrors the
    /// `LLM_ALLOW_USER_SHORTCUT_LANGUAGE` env var; env wins when both
    /// are set. Defaults to `true`. Independent from the four other
    /// kill-switches.
    pub allow_user_shortcut_language: Option<bool>,
    /// Whether users may permanently allow a tool from the
    /// approval card ("Toujours autoriser", plan 1796470390095) —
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
    /// Knobs for the `x_timeline` agent (plan 1790695073418).
    /// Mirrors [`crate::config::XTimelineConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot rather than
    /// silently dropping the section; the agent itself is only
    /// registered when the `x-agent` cargo feature is on.
    #[serde(default)]
    pub x_timeline: Option<TomlXTimelineConfig>,
    /// Knobs for the four `memory_*` agents (plan 1791267136806).
    /// Mirrors [`crate::config::MemoryAgentConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot; the agents
    /// are only registered when the `memory-agent` cargo feature is
    /// on. The `[agents.memory]` sub-table holds the
    /// `recalled_top_k` cap (default `10`).
    #[serde(default)]
    pub memory: Option<TomlMemoryConfig>,
    /// Knobs for the IMAP/SMTP email agent family (plan
    /// 1791566269874). Mirrors [`crate::config::EmailConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `email-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub email: Option<TomlEmailConfig>,
    /// Knobs for the ten read-only `github_*` agents (plan
    /// 1795597719368). Mirrors [`crate::config::agents::GithubConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `github-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub github: Option<TomlGithubConfig>,
    /// Knobs for the ten read-only `shortcut_*` agents (plan
    /// 1795597719369). Mirrors [`crate::config::agents::ShortcutConfig`].
    /// Parsed unconditionally so a TOML typo surfaces at boot; the
    /// agents are only registered when the `shortcut-agent` cargo
    /// feature is on.
    #[serde(default)]
    pub shortcut: Option<TomlShortcutConfig>,
    /// Knobs for the `local_list_files` / `local_read_file`
    /// agents (plan 1795894436141 residual §2). Mirrors
    /// [`crate::config::agents::LocalFsConfig`]. Parsed
    /// unconditionally so a TOML typo surfaces at boot; the agents
    /// are only registered when the `local-fs-agent` cargo feature
    /// is on AND `allowed_roots` is non-empty.
    #[serde(default)]
    pub local_fs: Option<TomlLocalFsConfig>,
    /// Knobs for the `local_exec` agent (plan 1796022909851 gap G1).
    /// Mirrors [`crate::config::agents::LocalExecConfig`]. Parsed
    /// unconditionally; the agent is only registered when the
    /// `local-exec-agent` cargo feature is on (default OFF) AND
    /// `local_fs.allowed_roots` is non-empty.
    #[serde(default)]
    pub local_exec: Option<TomlLocalExecConfig>,
    /// Knobs for the `mcp_*` agents (plan 1796030114001) — remote
    /// MCP servers projected into the registry. Mirrors
    /// [`crate::config::agents::McpConfig`]. Parsed unconditionally;
    /// registration only happens when the `mcp-agent` cargo feature
    /// is on.
    #[serde(default)]
    pub mcp: Option<TomlMcpConfig>,
}

/// `[agents.mcp]` — operator-level remote MCP servers + the global
/// knobs (plan 1796030114001). Mirrors
/// [`crate::config::agents::McpConfig`].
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

/// One entry of `[agents.mcp].servers[]` (plan 1796030114001).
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

/// Knobs for the `local_list_files` / `local_read_file` agents
/// (plan 1795894436141 residual §2) — read-only local-FS tools
/// sandboxed to `allowed_roots`. Mirrors
/// [`crate::config::agents::LocalFsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLocalFsConfig {
    /// Absolute paths the tools may read under. Empty = feature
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
}

/// Knobs for the `local_exec` agent (plan 1796022909851 gap G1) —
/// run one allowlisted command (argv array, no shell) inside the
/// `[agents.local_fs].allowed_roots` sandbox. Mirrors
/// [`crate::config::agents::LocalExecConfig`].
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
}

/// Knobs for the `memory_*` agents (plan 1791267136806).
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
}

/// WeatherAPI.com credentials for the `get_weather` tool.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWeatherConfig {
    pub api_key: Option<String>,
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
}

/// Knobs for the `unit_convert` tool (no API key). Mirrors
/// [`crate::config::UnitConvertConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlUnitConvertConfig {
    pub timeout_ms: Option<u64>,
}

/// Knobs for the `wikipedia` tool (no API key, only `User-Agent`).
/// Mirrors [`crate::config::WikipediaConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWikipediaConfig {
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
    pub user_agent: Option<String>,
}

/// Knobs for the `dictionary` tool (no API key). Mirrors
/// [`crate::config::DictionaryConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlDictionaryConfig {
    pub timeout_ms: Option<u64>,
    pub base_url: Option<String>,
}

/// Knobs for the `get_stock` tool (anonymous; no API key). Mirrors
/// [`crate::config::StockConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlStockConfig {
    pub timeout_ms: Option<u64>,
}

/// Knobs for the `read_document` tool. Mirrors
/// [`crate::config::ReadDocumentConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlReadDocumentConfig {
    pub timeout_ms: Option<u64>,
    pub max_extracted_chars: Option<usize>,
    pub max_pages_per_call: Option<u32>,
    pub max_page_chars_per_call: Option<usize>,
}

/// Knobs for the CalDAV plugin. Mirrors
/// [`crate::config::CalDavConfig`]. The agents are only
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
/// [`crate::config::XTimelineConfig`]. Parsed unconditionally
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
/// 1791566269874). Mirrors [`crate::config::EmailConfig`].
/// Parsed unconditionally so a TOML typo surfaces at boot; the
/// agents are only registered when the `email-agent` cargo
/// feature is on.
///
/// The `imap_allowlist` and `smtp_allowlist` are split so
/// operators can dial the read and write postures
/// independently — see the module-level comment on
/// [`crate::config::EmailConfig`] for the rationale.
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
/// [`crate::config::agents::GithubConfig`]. Parsed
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
    /// Persistent L2 cache TTL (plan 1795894436141 residual §1).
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
/// [`crate::config::agents::ShortcutConfig`]. Parsed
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

/// WebSocket frame-limit knobs and HTTP transport guardrails (S-1).
/// Mirrors [`crate::config::LimitsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLimitsConfig {
    pub max_audio_frame_samples: Option<usize>,
    pub required_sample_rate: Option<u32>,
    pub max_language_hint_bytes: Option<usize>,
    /// Per-request timeout for non-streaming routes, in milliseconds.
    /// Mirrors `REQUEST_TIMEOUT_MS`; env wins when both are set.
    pub request_timeout_ms: Option<u64>,
    /// Maximum size of a single HTTP request body, in bytes.
    /// Mirrors `BODY_LIMIT_BYTES`; env wins when both are set.
    pub body_limit_bytes: Option<usize>,
    /// Global cap on concurrent WebSocket sessions attached to
    /// `/ws`. Mirrors `WS_MAX_CONCURRENT`; env wins when both are set.
    pub ws_max_concurrent: Option<usize>,
    /// Per-source-IP cap on concurrent WebSocket sessions.
    /// Mirrors `WS_MAX_PER_IP`; env wins when both are set.
    pub ws_max_per_ip: Option<usize>,
}

/// Per-IP rate-limit knobs. Mirrors [`crate::config::RateLimitConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlRateLimitConfig {
    pub stt_per_min: Option<u32>,
    pub llm_per_min: Option<u32>,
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

/// Trusted-proxy knobs (security plan #5).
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

/// WebSocket STT pipeline knobs. Mirrors
/// [`crate::config::SttConfig`]. The runtime master switch
/// (`enabled`, mirrored by `STT_ENABLED`) sits here, alongside
/// the Whisper model path (mirrored by `WHISPER_MODEL_PATH` for
/// back-compat with deployments that pre-date the `[stt]`
/// section). When `enabled = false` the model path is ignored;
/// when `true` it is required. Always parsed so a build that
/// drops the STT feature still surfaces typos at boot.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSttConfig {
    pub enabled: Option<bool>,
    /// Path to the ggml-format whisper model. Mirrors the
    /// `WHISPER_MODEL_PATH` env var. Required when
    /// `enabled = true`; ignored otherwise.
    pub whisper_model_path: Option<String>,
}

/// Discussion-mode chat knobs. Mirrors [`crate::config::ChatConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlChatConfig {
    pub enabled: Option<bool>,
}

/// Piper TTS engine knobs. Mirrors [`crate::config::TtsConfig`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlTtsConfig {
    pub enabled: Option<bool>,
    pub model_dir: Option<String>,
    pub voice_en: Option<String>,
    pub voice_fr: Option<String>,
    pub default_lang: Option<String>,
    pub length_scale: Option<f32>,
    pub noise_scale: Option<f32>,
    pub noise_w: Option<f32>,
    pub max_input_chars: Option<usize>,
    /// Max concurrent Piper-rs synthesis calls on the bounded
    /// blocking pool (plan R4a). `None` = `1` (Piper is single-
    /// threaded in practice).
    pub synth_concurrency: Option<usize>,
    /// Max callers queued waiting for a concurrency permit (plan
    /// R1a). `None` = unbounded (no queue gate).
    pub synth_max_queue: Option<usize>,
    /// Maximum wait time for a concurrency permit, in
    /// milliseconds (plan R1a). `None` = unbounded.
    pub synth_queue_timeout_ms: Option<u64>,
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
}

/// `[blueprints]` TOML section (plan 1796228370881). See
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
    pub max_run_result_bytes: Option<usize>,
    pub max_run_seconds: Option<u64>,
    pub max_concurrent_runs_per_user: Option<usize>,
    pub max_runs_per_blueprint: Option<i64>,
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
            max_run_result_bytes: l.max_run_result_bytes.or(e.max_run_result_bytes),
            max_run_seconds: l.max_run_seconds.or(e.max_run_seconds),
            max_concurrent_runs_per_user: l
                .max_concurrent_runs_per_user
                .or(e.max_concurrent_runs_per_user),
            max_runs_per_blueprint: l.max_runs_per_blueprint.or(e.max_runs_per_blueprint),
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
/// `[llm]`, `[agents]`, `[agents.web_fetch]`, `[agents.get_weather]`,
/// `[tts]`)
/// are merged recursively with the same semantics — a `Some` inside a
/// later sub-table overrides only that specific field, leaving sibling
/// fields from the earlier config untouched.
pub fn merge_toml_configs(earlier: &TomlConfig, later: &TomlConfig) -> TomlConfig {
    TomlConfig {
        server: merge_toml_server(earlier.server.as_ref(), later.server.as_ref()),
        llm: merge_toml_llm(earlier.llm.as_ref(), later.llm.as_ref()),
        agents: merge_toml_agents(earlier.agents.as_ref(), later.agents.as_ref()),
        stt: merge_toml_stt(earlier.stt.as_ref(), later.stt.as_ref()),
        chat: merge_toml_chat(earlier.chat.as_ref(), later.chat.as_ref()),
        tts: merge_toml_tts(earlier.tts.as_ref(), later.tts.as_ref()),
        auth: merge_toml_auth(earlier.auth.as_ref(), later.auth.as_ref()),
        documents: merge_toml_documents(earlier.documents.as_ref(), later.documents.as_ref()),
        blueprints: merge_toml_blueprints(earlier.blueprints.as_ref(), later.blueprints.as_ref()),
        x_oauth: merge_toml_x_oauth(earlier.x_oauth.as_ref(), later.x_oauth.as_ref()),
        shortcut_oauth: merge_toml_shortcut_oauth(
            earlier.shortcut_oauth.as_ref(),
            later.shortcut_oauth.as_ref(),
        ),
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
            max_queue: l.max_queue.or(e.max_queue),
            inference_workers: l.inference_workers.or(e.inference_workers),
            session_idle_timeout_ms: l.session_idle_timeout_ms.or(e.session_idle_timeout_ms),
            infer_timeout_ms: l.infer_timeout_ms.or(e.infer_timeout_ms),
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
        // Later wins per-key (same shape as every other merge
        // helper): operator-provided entries override the
        // system-file default.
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
            max_audio_frame_samples: l.max_audio_frame_samples.or(e.max_audio_frame_samples),
            required_sample_rate: l.required_sample_rate.or(e.required_sample_rate),
            max_language_hint_bytes: l.max_language_hint_bytes.or(e.max_language_hint_bytes),
            request_timeout_ms: l.request_timeout_ms.or(e.request_timeout_ms),
            body_limit_bytes: l.body_limit_bytes.or(e.body_limit_bytes),
            ws_max_concurrent: l.ws_max_concurrent.or(e.ws_max_concurrent),
            ws_max_per_ip: l.ws_max_per_ip.or(e.ws_max_per_ip),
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
            stt_per_min: l.stt_per_min.or(e.stt_per_min),
            llm_per_min: l.llm_per_min.or(e.llm_per_min),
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

fn merge_toml_stt(
    earlier: Option<&TomlSttConfig>,
    later: Option<&TomlSttConfig>,
) -> Option<TomlSttConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlSttConfig {
            enabled: l.enabled.or(e.enabled),
            whisper_model_path: l
                .whisper_model_path
                .clone()
                .or_else(|| e.whisper_model_path.clone()),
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

fn merge_toml_tts(
    earlier: Option<&TomlTtsConfig>,
    later: Option<&TomlTtsConfig>,
) -> Option<TomlTtsConfig> {
    match (earlier, later) {
        (None, None) => None,
        (Some(e), None) => Some(e.clone()),
        (None, Some(l)) => Some(l.clone()),
        (Some(e), Some(l)) => Some(TomlTtsConfig {
            enabled: l.enabled.or(e.enabled),
            model_dir: l.model_dir.clone().or_else(|| e.model_dir.clone()),
            voice_en: l.voice_en.clone().or_else(|| e.voice_en.clone()),
            voice_fr: l.voice_fr.clone().or_else(|| e.voice_fr.clone()),
            default_lang: l.default_lang.clone().or_else(|| e.default_lang.clone()),
            length_scale: l.length_scale.or(e.length_scale),
            noise_scale: l.noise_scale.or(e.noise_scale),
            noise_w: l.noise_w.or(e.noise_w),
            max_input_chars: l.max_input_chars.or(e.max_input_chars),
            synth_concurrency: l.synth_concurrency.or(e.synth_concurrency),
            synth_max_queue: l.synth_max_queue.or(e.synth_max_queue),
            synth_queue_timeout_ms: l.synth_queue_timeout_ms.or(e.synth_queue_timeout_ms),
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
mod tests {
    use super::*;

    #[test]
    fn empty_toml_is_default() {
        let cfg: TomlConfig = toml::from_str("").unwrap();
        assert!(cfg.server.is_none());
        assert!(cfg.llm.is_none());
        assert!(cfg.agents.is_none());
        assert!(cfg.stt.is_none());
        assert!(cfg.tts.is_none());
    }

    #[test]
    fn full_toml_parses_with_per_tool_subtables() {
        let text = r#"
            [server]
            bind_addr = "127.0.0.1:9000"
            max_queue = 16

            [server.limits]
            max_audio_frame_samples = 100

            [server.rate_limits]
            stt_per_min = 60
            llm_per_min = 10

            [llm]
            enabled = true
            base_url = "http://localhost:11434"
            default_model = "qwen2.5"
            api_key = "abc"
            request_timeout_secs = 30
            cors_allow_origins = ["https://example.com"]
            system_prompt = "from-toml"
            llm_max_tool_rounds = 2

            [stt]
            enabled = true
            whisper_model_path = "/tmp/ggml-base.bin"

            [agents]
            enabled = true

            [agents.web_fetch]
            allow_public = true
            allowlist = ["*.example.com", "foo.bar"]
            max_bytes = 1024
            timeout_ms = 5000

            [agents.get_weather]
            api_key = "weather-key"
            timeout_ms = 4000
            base_url = "https://api.weatherapi.com"

            [tts]
            enabled = true
            model_dir = "/var/lib/nagent/piper"
            voice_en = "en_US-lessac-medium"
            length_scale = 1.1
        "#;
        let cfg: TomlConfig = toml::from_str(text).unwrap();
        let server = cfg.server.expect("server section parsed");
        assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(server.max_queue, Some(16));

        let limits = server.limits.expect("server.limits parsed");
        assert_eq!(limits.max_audio_frame_samples, Some(100));

        let rates = server.rate_limits.expect("server.rate_limits parsed");
        assert_eq!(rates.stt_per_min, Some(60));

        // The Whisper model path now lives under [stt], not [server].
        let stt = cfg.stt.expect("stt section parsed");
        assert_eq!(stt.enabled, Some(true));
        assert_eq!(
            stt.whisper_model_path.as_deref(),
            Some("/tmp/ggml-base.bin")
        );

        let agents = cfg.agents.expect("agents section parsed");
        assert_eq!(agents.enabled, Some(true));
        let llm = cfg.llm.expect("llm section parsed");
        assert_eq!(llm.llm_max_tool_rounds, Some(2));

        let wf = agents.web_fetch.expect("agents.web_fetch parsed");
        assert_eq!(wf.allow_public, Some(true));
        assert_eq!(wf.timeout_ms, Some(5000));

        let wx = agents.get_weather.expect("agents.get_weather parsed");
        assert_eq!(wx.api_key.as_deref(), Some("weather-key"));
        assert_eq!(wx.timeout_ms, Some(4000));

        let tts = cfg.tts.expect("tts section parsed");
        assert_eq!(tts.enabled, Some(true));
        assert_eq!(tts.model_dir.as_deref(), Some("/var/lib/nagent/piper"));
        assert_eq!(tts.voice_en.as_deref(), Some("en_US-lessac-medium"));
        assert_eq!(tts.length_scale, Some(1.1));
    }

    #[test]
    fn tts_section_merges_with_overrides() {
        let earlier: TomlConfig = toml::from_str(
            r#"
                [tts]
                enabled = true
                voice_en = "en_US-amy-low"
                length_scale = 1.0
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [tts]
                length_scale = 1.3
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let tts = merged.tts.expect("tts merged");
        assert_eq!(tts.enabled, Some(true), "kept from earlier");
        assert_eq!(tts.voice_en.as_deref(), Some("en_US-amy-low"), "kept");
        assert_eq!(tts.length_scale, Some(1.3), "later wins");
    }

    #[test]
    fn stt_merge_layered_configs() {
        // Earlier sets `enabled = true`, later sets `enabled = false`:
        // later wins (same per-key merge semantics as every other
        // section).
        let earlier: TomlConfig = toml::from_str(
            r#"
                [stt]
                enabled = true
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [stt]
                enabled = false
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let stt = merged.stt.expect("stt merged");
        assert_eq!(stt.enabled, Some(false), "later wins");

        // Earlier only → kept.
        let only_earlier: TomlConfig = toml::from_str(
            r#"
                [stt]
                enabled = false
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&only_earlier, &TomlConfig::default());
        let stt = merged.stt.expect("stt kept from earlier");
        assert_eq!(stt.enabled, Some(false));

        // Both None → no stt section in the merged config.
        let merged = merge_toml_configs(&TomlConfig::default(), &TomlConfig::default());
        assert!(merged.stt.is_none());
    }

    #[test]
    fn old_root_level_keys_are_rejected() {
        // After the move to [server], a stray root-level `bind_addr`
        // should fail loudly rather than silently fall back to the
        // default — guards against operators copy-pasting pre-refactor
        // snippets.
        let text = r#"bind_addr = "0.0.0.0:8080""#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(
            err.to_string().contains("bind_addr"),
            "unknown-field error must mention the offending key, got: {err}"
        );
    }

    #[test]
    fn unknown_field_is_rejected() {
        let text = r#"
            typo_field = 42
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("typo_field"),
            "unknown-field error must mention the offending key, got: {msg}"
        );
    }

    #[test]
    fn unknown_field_inside_server_is_rejected() {
        // A typo under [server] (e.g. `bind_adr`) must surface
        // rather than silently fall back to a default — same
        // rationale as `unknown_agent_subtable_is_rejected`.
        let text = r#"
            [server]
            bind_adr = "0.0.0.0:8080"
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(
            err.to_string().contains("bind_adr"),
            "unknown-field error must mention the offending key, got: {err}"
        );
    }

    #[test]
    fn unknown_agent_subtable_is_rejected() {
        // The agent tool list is fixed by the cargo features compiled
        // into the binary. A typo like `agents.web_fetxh` must surface
        // rather than silently be ignored.
        let text = r#"
            [agents]
            enabled = true

            [agents.web_fetxh]
            allow_public = true
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(err.to_string().contains("web_fetxh"));
    }

    #[test]
    fn from_file_missing_path_is_io_error() {
        let err = TomlConfig::from_file(Path::new("/does/not/exist.toml")).unwrap_err();
        match err {
            ConfigFileError::Io(path, _) => {
                assert!(path.contains("/does/not/exist.toml"));
            }
            other => panic!("expected Io error, got {other:?}"),
        }
    }

    #[test]
    fn from_file_invalid_toml_is_parse_error() {
        // Write straight to `/tmp` with a PID-scoped filename to avoid
        // parallel test runners trampling each other; cleanup is best
        // effort because the OS reclaims the inode on exit anyway.
        let path = std::env::temp_dir().join(format!(
            "nagent-bad-toml-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, "this is not = valid = toml ==").unwrap();
        let err = TomlConfig::from_file(&path).unwrap_err();
        let _ = std::fs::remove_file(&path);
        match err {
            ConfigFileError::Parse(p, _) => {
                assert!(p.contains("nagent-bad-toml-"), "path echo missing: {p}");
            }
            other => panic!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn merge_takes_later_over_earlier() {
        let earlier: TomlConfig = toml::from_str(
            r#"
                [server]
                bind_addr = "127.0.0.1:1111"
                max_queue = 8

                [server.rate_limits]
                stt_per_min = 60

                [stt]
                whisper_model_path = "/from/earlier.bin"

                [agents]
                enabled = true

                [agents.web_fetch]
                allow_public = false
                max_bytes = 1024
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [server]
                max_queue = 99

                [server.rate_limits]
                llm_per_min = 30

                [stt]
                whisper_model_path = "/from/later.bin"

                [llm]
                llm_max_tool_rounds = 7

                [agents.web_fetch]
                allow_public = true
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        // bind_addr only set in earlier → kept.
        let server = merged.server.expect("server section present after merge");
        assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:1111"));
        // max_queue in both → later wins.
        assert_eq!(server.max_queue, Some(99));
        // whisper_model_path in both (now under [stt]) → later wins.
        let stt = merged.stt.expect("stt section present after merge");
        assert_eq!(stt.whisper_model_path.as_deref(), Some("/from/later.bin"));
        // stt_per_min only in earlier → kept; llm_per_min only in later → kept.
        let rates = server.rate_limits.expect("rate_limits merged");
        assert_eq!(rates.stt_per_min, Some(60));
        assert_eq!(rates.llm_per_min, Some(30));

        let agents = merged.agents.expect("agents section present after merge");
        // enabled only in earlier → kept.
        assert_eq!(agents.enabled, Some(true));
        let llm = merged.llm.expect("llm section present after merge");
        // llm_max_tool_rounds only in later → taken from later.
        assert_eq!(llm.llm_max_tool_rounds, Some(7));

        let wf = agents
            .web_fetch
            .expect("web_fetch section present after merge");
        // allow_public in both → later wins.
        assert_eq!(wf.allow_public, Some(true));
        // max_bytes only in earlier → kept.
        assert_eq!(wf.max_bytes, Some(1024));
    }

    #[test]
    fn merge_with_earlier_only_is_identity() {
        let earlier: TomlConfig = toml::from_str(
            r#"
                [server]
                bind_addr = "127.0.0.1:2222"
                max_queue = 4
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str("").unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let server = merged.server.expect("server section present after merge");
        assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:2222"));
        assert_eq!(server.max_queue, Some(4));
    }

    #[test]
    fn merge_with_later_only_takes_all_from_later() {
        let earlier: TomlConfig = toml::from_str("").unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [server]
                bind_addr = "127.0.0.1:3333"
                max_queue = 64
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let server = merged.server.expect("server section present after merge");
        assert_eq!(server.bind_addr.as_deref(), Some("127.0.0.1:3333"));
        assert_eq!(server.max_queue, Some(64));
    }

    #[test]
    fn full_auth_toml_parses_with_subtables() {
        // The full [auth] block — mirrors the example in
        // examples/config.toml.example. We deliberately keep the
        // rp_id + origins pairing correct so a future regression in
        // the schema (e.g. dropping one of the sub-tables) fails the
        // parse loudly rather than silently losing the WebAuthn
        // config.
        let text = r#"
            [auth]
            enabled = true
            backends = ["local", "oidc", "passkey"]
            public_url = "https://nagent.example.com"
            session_ttl_days = 14
            csrf_header = "x-csrf-token"

            [auth.db]
            backend = "postgres"
            url = "postgres://nagent:pwd@db/nagent"
            max_connections = 32

            [auth.password]
            argon2_memory_kib = 19456
            argon2_iterations = 3
            argon2_parallelism = 1
            min_password_length = 12
            allow_registration = false

            [auth.oidc]
            auto_provision = false
            issuer = "https://keycloak.example.com/realms/nagent"
            client_id = "nagent"
            client_secret = "shh"
            scopes = ["openid", "email", "profile", "groups"]
            required_groups = ["users"]
            role_claim = "groups"

            [auth.passkey]
            self_registration = false
            rp_id = "nagent.example.com"
            rp_name = "nagent"
            origins = ["https://nagent.example.com"]
        "#;
        let cfg: TomlConfig = toml::from_str(text).expect("full auth TOML must parse");
        let auth = cfg.auth.expect("auth section parsed");
        assert_eq!(auth.enabled, Some(true));
        assert_eq!(
            auth.backends,
            Some(vec!["local".into(), "oidc".into(), "passkey".into()])
        );
        assert_eq!(auth.session_ttl_days, Some(14));
        let db = auth.db.expect("auth.db parsed");
        assert_eq!(db.backend.as_deref(), Some("postgres"));
        assert_eq!(db.max_connections, Some(32));
        let pwd = auth.password.expect("auth.password parsed");
        assert_eq!(pwd.argon2_iterations, Some(3));
        assert_eq!(pwd.allow_registration, Some(false));
        let oidc = auth.oidc.expect("auth.oidc parsed");
        assert_eq!(
            oidc.issuer.as_deref(),
            Some("https://keycloak.example.com/realms/nagent")
        );
        let pk = auth.passkey.expect("auth.passkey parsed");
        assert_eq!(pk.rp_id.as_deref(), Some("nagent.example.com"));
        let origins = pk.origins.as_deref().expect("origins parsed");
        assert_eq!(origins, &["https://nagent.example.com".to_string()][..]);
    }

    #[test]
    fn unknown_field_inside_auth_is_rejected() {
        // The auth schema is fixed by the cargo features compiled
        // into the binary. A typo under `[auth]` must surface as a
        // parse error, not silently revert to the default.
        let text = r#"
            [auth]
            enabeld = true
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(
            err.to_string().contains("enabeld"),
            "unknown-field error must mention the offending key, got: {err}"
        );
    }

    #[test]
    fn merge_takes_later_over_earlier_for_auth() {
        // The same "later overrides earlier" semantics the other
        // sub-tables obey must apply to `[auth]` too — operator
        // changes in the XDG-user file must win over the system
        // file's defaults.
        let earlier: TomlConfig = toml::from_str(
            r#"
                [auth]
                enabled = true
                backends = ["local"]
                session_ttl_days = 7

                [auth.password]
                min_password_length = 8
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [auth]
                backends = ["local", "oidc"]
                session_ttl_days = 30

                [auth.password]
                min_password_length = 12
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let auth = merged.auth.expect("auth section present after merge");
        // enabled only in earlier → kept.
        assert_eq!(auth.enabled, Some(true));
        // backends in both → later wins.
        assert_eq!(auth.backends, Some(vec!["local".into(), "oidc".into()]));
        // session_ttl_days in both → later wins.
        assert_eq!(auth.session_ttl_days, Some(30));
        let pwd = auth.password.expect("auth.password merged");
        assert_eq!(pwd.min_password_length, Some(12), "later wins");
    }
}

#[cfg(test)]
mod github_config_tests {
    use super::*;

    #[test]
    fn agents_github_subtable_parses() {
        let text = r#"
            [agents.github]
            timeout_ms = 12_000
            max_items = 50
            max_body_bytes = 32_768
            cache_ttl_secs = 30
            allowlist = ["api.github.com", "ghes.example.com"]
            base_url = "https://ghes.example.com/api/v3"
        "#;
        let cfg: TomlConfig = toml::from_str(text).unwrap();
        let gh = cfg
            .agents
            .and_then(|a| a.github)
            .expect("agents.github parsed");
        assert_eq!(gh.timeout_ms, Some(12_000));
        assert_eq!(gh.max_items, Some(50));
        assert_eq!(gh.max_body_bytes, Some(32_768));
        assert_eq!(gh.cache_ttl_secs, Some(30));
        assert_eq!(
            gh.allowlist.as_deref(),
            Some(&["api.github.com".to_string(), "ghes.example.com".to_string()][..])
        );
        assert_eq!(
            gh.base_url.as_deref(),
            Some("https://ghes.example.com/api/v3")
        );
    }

    #[test]
    fn agents_github_unknown_field_is_rejected() {
        // `deny_unknown_fields` on TomlGithubConfig: a typo must
        // fail loudly at boot (AGENTS.md §5 — the documented
        // contract is the TOML schema).
        let text = r#"
            [agents.github]
            timeoutm_ms = 1000
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(
            err.to_string().contains("timeoutm_ms"),
            "unknown-field error must mention the offending key, got: {err}"
        );
    }

    #[test]
    fn agents_github_merges_later_wins() {
        let earlier: TomlConfig = toml::from_str(
            r#"
                [agents.github]
                timeout_ms = 1_000
                max_items = 10
                base_url = "https://ghes.example.com/api/v3"
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [agents.github]
                timeout_ms = 2_000
                allowlist = ["ghes.example.com"]
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let gh = merged
            .agents
            .and_then(|a| a.github)
            .expect("merged agents.github");
        // later wins where both set it.
        assert_eq!(gh.timeout_ms, Some(2_000));
        // only in later → carried over.
        assert_eq!(
            gh.allowlist.as_deref(),
            Some(&["ghes.example.com".to_string()][..])
        );
        // only in earlier → kept.
        assert_eq!(gh.max_items, Some(10));
        assert_eq!(
            gh.base_url.as_deref(),
            Some("https://ghes.example.com/api/v3")
        );
    }
}

#[cfg(test)]
mod shortcut_config_tests {
    use super::*;

    #[test]
    fn agents_shortcut_subtable_parses() {
        let text = r#"
            [agents.shortcut]
            timeout_ms = 12_000
            max_items = 150
            max_body_bytes = 32_768
            cache_ttl_secs = 30
            allowlist = ["api.app.shortcut.com"]
            base_url = "https://api.app.shortcut.com/api/v3"
            backlog_query = "is:story is:unstarted"
        "#;
        let cfg: TomlConfig = toml::from_str(text).unwrap();
        let sc = cfg
            .agents
            .and_then(|a| a.shortcut)
            .expect("agents.shortcut parsed");
        assert_eq!(sc.timeout_ms, Some(12_000));
        assert_eq!(sc.max_items, Some(150));
        assert_eq!(sc.max_body_bytes, Some(32_768));
        assert_eq!(sc.cache_ttl_secs, Some(30));
        assert_eq!(
            sc.allowlist.as_deref(),
            Some(&["api.app.shortcut.com".to_string()][..])
        );
        assert_eq!(
            sc.base_url.as_deref(),
            Some("https://api.app.shortcut.com/api/v3")
        );
        assert_eq!(sc.backlog_query.as_deref(), Some("is:story is:unstarted"));
    }

    #[test]
    fn agents_shortcut_unknown_field_is_rejected() {
        // `deny_unknown_fields` on TomlShortcutConfig: a typo must
        // fail loudly at boot (AGENTS.md §5 — the documented
        // contract is the TOML schema).
        let text = r#"
            [agents.shortcut]
            timeoutm_ms = 1000
        "#;
        let err = toml::from_str::<TomlConfig>(text).unwrap_err();
        assert!(
            err.to_string().contains("timeoutm_ms"),
            "unknown-field error must mention the offending key, got: {err}"
        );
    }

    #[test]
    fn agents_shortcut_merges_later_wins() {
        let earlier: TomlConfig = toml::from_str(
            r#"
                [agents.shortcut]
                timeout_ms = 1_000
                max_items = 10
                backlog_query = "is:story is:unstarted"
            "#,
        )
        .unwrap();
        let later: TomlConfig = toml::from_str(
            r#"
                [agents.shortcut]
                timeout_ms = 2_000
                allowlist = ["api.app.shortcut.com"]
            "#,
        )
        .unwrap();
        let merged = merge_toml_configs(&earlier, &later);
        let sc = merged
            .agents
            .and_then(|a| a.shortcut)
            .expect("merged agents.shortcut");
        // later wins where both set it.
        assert_eq!(sc.timeout_ms, Some(2_000));
        // only in later → carried over.
        assert_eq!(
            sc.allowlist.as_deref(),
            Some(&["api.app.shortcut.com".to_string()][..])
        );
        // only in earlier → kept.
        assert_eq!(sc.max_items, Some(10));
        assert_eq!(sc.backlog_query.as_deref(), Some("is:story is:unstarted"));
    }
}
