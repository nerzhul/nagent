//! `agents` — `[agents]` section + per-agent config parsers.
//!
//! Config unification: the per-agent runtime
//! structs live in `nagent-agents` as plain data (no TOML/env
//! knowledge); this module owns the env/TOML/default resolution and
//! the `parse_*` functions fill those structs directly — no mirror
//! structs, no conversion glue. The static factory table that turns
//! an `&AgentConfigs` into concrete agent instances lives on
//! `nagent_agents::AgentRegistry::from_config`.
//!
//! Two structs deliberately stay server-side:
//!
//! - [`SkillsConfig`] — parsed from the top-level `[skills]`
//!   section; only the master switch crosses into the agents crate
//!   (`SkillsAgentConfig`), the byte/count caps are enforced by the
//!   server-side skills block builder.
//! - [`EmailConfig`] — operator wrapper keeping the TLS-posture
//!   knobs the probes enforce; the protocol knobs live in the
//!   embedded agents-crate `EmailAgentConfig`.
//!
//! The accepted env/TOML names, defaults, types and ranges are the
//! documented contract (AGENTS.md §5); `tests/config_parity.rs`
//! pins the fully-resolved `AgentConfig` under a defaults / TOML /
//! env / precedence matrix so a parser transcription mistake cannot
//! ship silently.

use crate::config::file::TomlAgentConfig;
use crate::config::{ConfigError, env_opt, resolve_csv, resolve_opt_string, resolve_primitive};
use nagent_agents::{
    ALLOWABLE_GIT_WRITE_VERBS, CalDavAgentConfig, DictionaryAgentConfig, EmailAgentConfig,
    GithubAgentConfig, LocalExecAgentConfig, LocalFsAgentConfig, McpAgentConfig, MemoryAgentConfig,
    MetricsAgentConfig, ReadDocumentAgentConfig, ShortcutAgentConfig, StockAgentConfig,
    UnitConvertAgentConfig, WeatherAgentConfig, WebFetchAgentConfig, WikipediaAgentConfig,
    XTimelineAgentConfig,
};

/// Configuration for server-side chat agents.
///
/// `enabled` is the master switch for the `/v1/agents*` HTTP routes
/// and the LLM-proxy tool-loop. The per-agent sub-configs are
/// honoured whenever `enabled` is true; each agent applies its own
/// sandbox policy on top of the global settings.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Master switch. When `false`, no agents are registered, the LLM
    /// proxy injects no `tools` field, and `/v1/agents` returns `[]`.
    /// Defaults to `true` so first-time users get the wired-up
    /// experience; set `AGENTS_ENABLED=false` to disable.
    pub enabled: bool,
    /// Sandbox + transfer knobs for the built-in `web_fetch` agent.
    /// Always parsed; the agent is only registered when the `web-agent`
    /// cargo feature is on AND `enabled` is true.
    pub web_fetch: WebFetchAgentConfig,
    /// WeatherAPI.com credentials for the `get_weather` agent. The
    /// agent refuses to run when `api_key` is empty — register at
    /// <https://www.weatherapi.com/> for a free key.
    pub weather: WeatherAgentConfig,
    /// Knobs for the `unit_convert` agent. Empty by default (the agent
    /// has no API key and a sensible default timeout/base URL).
    pub unit_convert: UnitConvertAgentConfig,
    /// Knobs for the `wikipedia` agent. Empty by default (no API key,
    /// only a `User-Agent` header is required by Wikimedia).
    pub wikipedia: WikipediaAgentConfig,
    /// Knobs for the `dictionary` agent (no API key — anonymous
    /// Free Dictionary API).
    pub dictionary: DictionaryAgentConfig,
    /// Knobs for the `get_stock` agent (no API key — anonymous
    /// Yahoo Finance fallback).
    pub stock: StockAgentConfig,
    /// Knobs for the `read_document` agent (server-bound doc
    /// access via the `DocumentSource` trait). The agent itself
    /// is auto-registered when the master `[agents].enabled`
    /// switch is on AND `[documents].enabled = true` produced a
    /// `DocumentStore` at boot — no separate
    /// `read_document_enabled` flag. The TOML field is kept
    /// around for the per-agent knobs (timeout, max chars) but
    /// the historical `read_document_enabled = true` line is
    /// silently ignored.
    pub read_document: ReadDocumentAgentConfig,
    /// Knobs for the CalDAV plugin. v1
    /// exposes three LLM tools (`caldav_list_events`,
    /// `caldav_get_event`, `caldav_create_event`) and a
    /// setup-only HTTP probe endpoint; the field is always
    /// parsed; the actual agents are only registered when the
    /// `caldav-agent` cargo feature is on.
    pub caldav: CalDavAgentConfig,
    /// Knobs for the X timeline agent. The
    /// field is always parsed; the actual agent is only
    /// registered when the `x-agent` cargo feature is on.
    pub x_timeline: XTimelineAgentConfig,
    /// Knobs for the four `memory_*` agents.
    /// The field is always parsed; the actual agents are only
    /// registered when the `memory-agent` cargo feature is on.
    pub memory: MemoryAgentConfig,
    /// Knobs for the skills subsystem.
    /// Not parsed from `[agents]` — the top-level `[skills]` section
    /// is resolved in `Config::from_env_with_toml`, which fills this
    /// field after `AgentConfig::from_env_with_toml` runs (same
    /// pattern as `sandboxes`).
    pub skills: SkillsConfig,
    /// Knobs for the IMAP/SMTP email agent family (plan
    /// 1791566269874). The field is always parsed; the actual
    /// agents are only registered when the `email-agent` cargo
    /// feature is on.
    pub email: EmailConfig,
    /// Knobs for the ten read-only `github_*` agents (plan
    /// 1795597719368). The field is always parsed; the actual
    /// agents are only registered when the `github-agent` cargo
    /// feature is on.
    pub github: GithubAgentConfig,
    /// Knobs for the ten read-only `shortcut_*` agents (plan
    /// 1795597719369). The field is always parsed; the actual
    /// agents are only registered when the `shortcut-agent` cargo
    /// feature is on.
    pub shortcut: ShortcutAgentConfig,
    /// Knobs for the `local_list_files` / `local_read_file` agents.
    /// The field is always
    /// parsed; the actual agents are only registered when the
    /// `local-fs-agent` cargo feature is on AND `allowed_roots` is
    /// non-empty (empty = feature disabled).
    pub local_fs: LocalFsAgentConfig,
    /// Knobs for the `local_exec` agent.
    /// Always parsed; the agent is only registered when the
    /// `local-exec-agent` cargo feature is on (part of `all-agents`)
    /// AND `local_fs.allowed_roots` is non-empty (or `[sandboxes]` is
    /// enabled).
    pub local_exec: LocalExecAgentConfig,
    /// Knobs for the `mcp_*` agents — remote
    /// MCP servers. Always parsed; registration only happens when
    /// the `mcp-agent` cargo feature is on.
    pub mcp: McpAgentConfig,
    /// Operator egress policy for the `query_metrics` agent (HL13).
    /// Always parsed; registration only happens when the
    /// `metrics-agent` cargo feature is on. Endpoint URLs and mTLS
    /// material are per-user vault config — this section holds no
    /// URL and no cert field by design.
    pub metrics: MetricsAgentConfig,
    /// Dev-sandbox exec policy. Not parsed from
    /// `[agents]` — the top-level `[sandboxes]` section is not in
    /// scope of `from_env_with_toml` here, so `Config::from_env_with_toml`
    /// fills this field in after resolving `[sandboxes]`.
    pub sandboxes: nagent_agents::SandboxAgentConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            web_fetch: WebFetchAgentConfig::default(),
            weather: WeatherAgentConfig::default(),
            unit_convert: UnitConvertAgentConfig::default(),
            wikipedia: WikipediaAgentConfig::default(),
            dictionary: DictionaryAgentConfig::default(),
            stock: StockAgentConfig::default(),
            read_document: ReadDocumentAgentConfig::default(),
            caldav: CalDavAgentConfig::default(),
            x_timeline: XTimelineAgentConfig::default(),
            memory: MemoryAgentConfig::default(),
            skills: SkillsConfig::default(),
            email: EmailConfig::default(),
            github: GithubAgentConfig::default(),
            shortcut: ShortcutAgentConfig::default(),
            local_fs: LocalFsAgentConfig::default(),
            local_exec: LocalExecAgentConfig::default(),
            mcp: McpAgentConfig::default(),
            metrics: MetricsAgentConfig::default(),
            sandboxes: nagent_agents::SandboxAgentConfig::default(),
        }
    }
}

impl AgentConfig {
    pub fn from_env_with_toml(toml: Option<&TomlAgentConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("AGENTS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "AGENTS_ENABLED",
            )?,
            web_fetch: parse_web_fetch(toml.web_fetch.as_ref())?,
            weather: parse_weather(toml.get_weather.as_ref())?,
            unit_convert: parse_unit_convert(toml.unit_convert.as_ref())?,
            wikipedia: parse_wikipedia(toml.wikipedia.as_ref())?,
            dictionary: parse_dictionary(toml.dictionary.as_ref())?,
            stock: parse_stock(toml.stock.as_ref())?,
            read_document: parse_read_document(toml.read_document.as_ref())?,
            caldav: parse_caldav(toml.caldav.as_ref())?,
            x_timeline: parse_x_timeline(toml.x_timeline.as_ref())?,
            memory: parse_memory(toml.memory.as_ref())?,
            // Filled in by `Config::from_env_with_toml` after the
            // top-level `[skills]` section is resolved (same pattern
            // as `sandboxes`).
            skills: SkillsConfig::default(),
            email: parse_email(toml.email.as_ref())?,
            github: parse_github(toml.github.as_ref())?,
            shortcut: parse_shortcut(toml.shortcut.as_ref())?,
            local_fs: parse_local_fs(toml.local_fs.as_ref())?,
            local_exec: parse_local_exec(toml.local_exec.as_ref())?,
            mcp: parse_mcp(toml.mcp.as_ref())?,
            metrics: parse_metrics(toml.metrics.as_ref())?,
            // Filled in by `Config::from_env_with_toml` after
            // `[sandboxes]` is resolved (the `[agents]` TOML section
            // does not see it).
            sandboxes: nagent_agents::SandboxAgentConfig::default(),
        })
    }
}

/// Parse the `[agents.memory]` table into the agents-crate
/// [`MemoryAgentConfig`].
///
/// The `[agents.memory]` table only exposes `recalled_top_k` — a
/// single cap that bounds the number of rows the LLM ever sees in
/// one round. A larger config surface (per-call `limit`, throttling
/// window, etc.) is reserved for a follow-up plan once we have
/// usage data on the auto-prompt size.
///
/// Env `MEMORY_TOP_K`, TOML key `[agents.memory].recalled_top_k`;
/// clamped to `[1, 64]` (`nagent_db::memories::RECALL_HARD_LIMIT`).
pub fn parse_memory(
    toml: Option<&crate::config::file::TomlMemoryConfig>,
) -> Result<MemoryAgentConfig, ConfigError> {
    let defaults = MemoryAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(MemoryAgentConfig {
        recalled_top_k: resolve_primitive(
            env_opt("MEMORY_TOP_K").as_deref(),
            toml.recalled_top_k,
            defaults.recalled_top_k,
            "MEMORY_TOP_K",
        )?
        .clamp(1, 64),
    })
}

/// Knobs for the skills subsystem.
/// Parsed from the top-level `[skills]` section (not `[agents]`);
/// env vars win over TOML, defaults last.
///
/// Server-side config on purpose: only the master `enabled` switch
/// crosses into the agents crate (as `SkillsAgentConfig`); the
/// byte/count caps are enforced server-side by the `SkillSource`
/// adapter and the per-round skills-block builder.
#[derive(Debug, Clone)]
pub struct SkillsConfig {
    /// Master switch: when `false` the `load_skill` / `save_skill`
    /// descriptors refuse to build and no block is injected. Env
    /// `SKILLS_ENABLED`. Default `true`.
    pub enabled: bool,
    /// Per-user row cap. Env `SKILLS_MAX_PER_USER`. Default 64 —
    /// must stay <= `nagent_db::skills::MAX_SKILLS_PER_USER`.
    pub max_skills_per_user: i64,
    /// Per-skill body cap, bytes. Env `SKILLS_MAX_BODY_BYTES`.
    /// Default 32_768.
    pub max_body_bytes: usize,
    /// Max skills listed in the injected block. Env
    /// `SKILLS_MAX_LISTED`. Default 8.
    pub max_listed: usize,
    /// Injected block byte cap. Env `SKILLS_MAX_BLOCK_BYTES`.
    /// Default 2_048.
    pub max_block_bytes: usize,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_skills_per_user: 64,
            max_body_bytes: 32_768,
            max_listed: 8,
            max_block_bytes: 2_048,
        }
    }
}

impl SkillsConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlSkillsConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        let max_body_bytes = resolve_primitive(
            env_opt("SKILLS_MAX_BODY_BYTES").as_deref(),
            toml.max_body_bytes,
            defaults.max_body_bytes,
            "SKILLS_MAX_BODY_BYTES",
        )?;
        Ok(Self {
            enabled: resolve_primitive(
                env_opt("SKILLS_ENABLED").as_deref(),
                toml.enabled,
                defaults.enabled,
                "SKILLS_ENABLED",
            )?,
            max_skills_per_user: resolve_primitive(
                env_opt("SKILLS_MAX_PER_USER").as_deref(),
                toml.max_skills_per_user,
                defaults.max_skills_per_user,
                "SKILLS_MAX_PER_USER",
            )?
            .clamp(1, nagent_db::skills::MAX_SKILLS_PER_USER),
            max_body_bytes: max_body_bytes.clamp(1, nagent_db::skills::MAX_SKILL_BODY_BYTES),
            max_listed: resolve_primitive(
                env_opt("SKILLS_MAX_LISTED").as_deref(),
                toml.max_listed,
                defaults.max_listed,
                "SKILLS_MAX_LISTED",
            )?
            .clamp(1, 64),
            max_block_bytes: resolve_primitive(
                env_opt("SKILLS_MAX_BLOCK_BYTES").as_deref(),
                toml.max_block_bytes,
                defaults.max_block_bytes,
                "SKILLS_MAX_BLOCK_BYTES",
            )?
            .clamp(64, 16 * 1024),
        })
    }
}

/// Parse the `[agents.web_fetch]` section into the agents-crate
/// [`WebFetchAgentConfig`].
///
/// Env `WEB_FETCH_ALLOW_PUBLIC` / `WEB_FETCH_ALLOWLIST` /
/// `WEB_FETCH_MAX_BYTES` / `WEB_FETCH_TIMEOUT_MS` /
/// `WEB_FETCH_USER_AGENT`; TOML keys `allow_public` / `allowlist` /
/// `max_bytes` / `timeout_ms` / `user_agent`; defaults from
/// [`WebFetchAgentConfig::default`].
pub fn parse_web_fetch(
    toml: Option<&crate::config::file::TomlWebFetchConfig>,
) -> Result<WebFetchAgentConfig, ConfigError> {
    let defaults = WebFetchAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(WebFetchAgentConfig {
        allow_public: resolve_primitive(
            env_opt("WEB_FETCH_ALLOW_PUBLIC").as_deref(),
            toml.allow_public,
            defaults.allow_public,
            "WEB_FETCH_ALLOW_PUBLIC",
        )?,
        allowlist: resolve_csv(
            env_opt("WEB_FETCH_ALLOWLIST").as_deref(),
            toml.allowlist,
            defaults.allowlist,
        ),
        max_bytes: resolve_primitive(
            env_opt("WEB_FETCH_MAX_BYTES").as_deref(),
            toml.max_bytes,
            defaults.max_bytes,
            "WEB_FETCH_MAX_BYTES",
        )?,
        timeout_ms: resolve_primitive(
            env_opt("WEB_FETCH_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "WEB_FETCH_TIMEOUT_MS",
        )?,
        user_agent: resolve_opt_string(
            env_opt("WEB_FETCH_USER_AGENT").as_deref(),
            toml.user_agent.as_deref(),
        )
        .unwrap_or_else(|| defaults.user_agent.clone()),
    })
}

/// Parse the `[agents.get_weather]` section into the agents-crate
/// [`WeatherAgentConfig`].
///
/// The free WeatherAPI.com tier covers 1M calls/month and returns
/// current conditions + 14-day forecast + 24h hourly + history +
/// astronomy (sunrise/sunset, moon phase) for any location. The
/// agent is hard-failed when `api_key` is empty: an unauthenticated
/// user gets a clear error pointing at the signup page rather than
/// a confusing 401 from the upstream.
///
/// Env `WEATHER_API_KEY` / `WEATHER_TIMEOUT_MS` / `WEATHER_BASE_URL`;
/// TOML keys `api_key` / `timeout_ms` / `base_url`; defaults from
/// [`WeatherAgentConfig::default`].
pub fn parse_weather(
    toml: Option<&crate::config::file::TomlWeatherConfig>,
) -> Result<WeatherAgentConfig, ConfigError> {
    let defaults = WeatherAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(WeatherAgentConfig {
        api_key: resolve_opt_string(
            env_opt("WEATHER_API_KEY").as_deref(),
            toml.api_key.as_deref(),
        )
        .unwrap_or_default(),
        timeout_ms: resolve_primitive(
            env_opt("WEATHER_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "WEATHER_TIMEOUT_MS",
        )?,
        base_url: resolve_opt_string(
            env_opt("WEATHER_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
    })
}

/// Parse the `[agents.unit_convert]` section into the agents-crate
/// [`UnitConvertAgentConfig`]. Env `UNIT_CONVERT_TIMEOUT_MS`; TOML
/// key `timeout_ms`. Pure local agent — no API key.
pub fn parse_unit_convert(
    toml: Option<&crate::config::file::TomlUnitConvertConfig>,
) -> Result<UnitConvertAgentConfig, ConfigError> {
    let defaults = UnitConvertAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(UnitConvertAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("UNIT_CONVERT_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "UNIT_CONVERT_TIMEOUT_MS",
        )?,
    })
}

/// Parse the `[agents.wikipedia]` section into the agents-crate
/// [`WikipediaAgentConfig`].
///
/// Wikipedia's REST API is anonymous (no API key) and unlimited for
/// reasonable use, but Wikimedia's policy requires a `User-Agent`
/// header identifying the client. The agent sets one unconditionally;
/// `user_agent` is exposed so operators can customise the contact
/// string (e.g. add their own contact URL).
///
/// Env `WIKIPEDIA_TIMEOUT_MS` / `WIKIPEDIA_BASE_URL` /
/// `WIKIPEDIA_USER_AGENT`; TOML keys `timeout_ms` / `base_url` /
/// `user_agent`.
pub fn parse_wikipedia(
    toml: Option<&crate::config::file::TomlWikipediaConfig>,
) -> Result<WikipediaAgentConfig, ConfigError> {
    let defaults = WikipediaAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(WikipediaAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("WIKIPEDIA_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "WIKIPEDIA_TIMEOUT_MS",
        )?,
        base_url: resolve_opt_string(
            env_opt("WIKIPEDIA_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
        user_agent: resolve_opt_string(
            env_opt("WIKIPEDIA_USER_AGENT").as_deref(),
            toml.user_agent.as_deref(),
        )
        .unwrap_or_else(|| defaults.user_agent.clone()),
    })
}

/// Parse the `[agents.dictionary]` section into the agents-crate
/// [`DictionaryAgentConfig`].
///
/// The Free Dictionary API (<https://api.dictionaryapi.dev/>) is
/// anonymous (no API key required) and returns definitions,
/// phonetics, examples, and synonyms for English words. The agent
/// calls it over plain HTTPS; no `User-Agent` policy to honour, no
/// rate-limit beyond the published fair-use cap.
///
/// Env `DICTIONARY_TIMEOUT_MS` / `DICTIONARY_BASE_URL`; TOML keys
/// `timeout_ms` / `base_url`.
pub fn parse_dictionary(
    toml: Option<&crate::config::file::TomlDictionaryConfig>,
) -> Result<DictionaryAgentConfig, ConfigError> {
    let defaults = DictionaryAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(DictionaryAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("DICTIONARY_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "DICTIONARY_TIMEOUT_MS",
        )?,
        base_url: resolve_opt_string(
            env_opt("DICTIONARY_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
    })
}

/// Parse the `[agents.stock]` section into the agents-crate
/// [`StockAgentConfig`] (Twelve Data).
/// The API key is operator-level (env `STOCK_API_KEY` / TOML
/// `[agents.stock].api_key`), never a per-user vault credential.
pub fn parse_stock(
    toml: Option<&crate::config::file::TomlStockConfig>,
) -> Result<StockAgentConfig, ConfigError> {
    let defaults = StockAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(StockAgentConfig {
        api_key: resolve_opt_string(env_opt("STOCK_API_KEY").as_deref(), toml.api_key.as_deref())
            .unwrap_or_default(),
        timeout_ms: resolve_primitive(
            env_opt("STOCK_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "STOCK_TIMEOUT_MS",
        )?,
        base_url: resolve_opt_string(
            env_opt("STOCK_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
        requests_per_minute: resolve_primitive(
            env_opt("STOCK_REQUESTS_PER_MINUTE").as_deref(),
            toml.requests_per_minute,
            defaults.requests_per_minute,
            "STOCK_REQUESTS_PER_MINUTE",
        )?,
    })
}

/// Parse the `[agents.read_document]` section into the agents-crate
/// [`ReadDocumentAgentConfig`] (server-bound doc access via the
/// `DocumentSource` trait).
pub fn parse_read_document(
    toml: Option<&crate::config::file::TomlReadDocumentConfig>,
) -> Result<ReadDocumentAgentConfig, ConfigError> {
    let defaults = ReadDocumentAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(ReadDocumentAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("READ_DOCUMENT_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "READ_DOCUMENT_TIMEOUT_MS",
        )?,
        max_extracted_chars: resolve_primitive(
            env_opt("READ_DOCUMENT_MAX_CHARS").as_deref(),
            toml.max_extracted_chars,
            defaults.max_extracted_chars,
            "READ_DOCUMENT_MAX_CHARS",
        )?,
        max_pages_per_call: resolve_primitive(
            env_opt("READ_DOCUMENT_MAX_PAGES").as_deref(),
            toml.max_pages_per_call,
            defaults.max_pages_per_call,
            "READ_DOCUMENT_MAX_PAGES",
        )?,
        max_page_chars_per_call: resolve_primitive(
            env_opt("READ_DOCUMENT_MAX_PAGE_CHARS").as_deref(),
            toml.max_page_chars_per_call,
            defaults.max_page_chars_per_call,
            "READ_DOCUMENT_MAX_PAGE_CHARS",
        )?,
    })
}

/// Parse the `[agents.caldav]` section into the agents-crate
/// [`CalDavAgentConfig`].
///
/// v1 ships three LLM tools — `caldav_list_events`,
/// `caldav_get_event`, `caldav_create_event` — and a
/// setup-only `caldav_list_calendars` HTTP endpoint. The
/// `allowlist` is mandatory for any deployment that talks to
/// a public CalDAV server: when empty, the default-deny SSRF
/// policy of the egress layer rejects every public host.
pub fn parse_caldav(
    toml: Option<&crate::config::file::TomlCalDavConfig>,
) -> Result<CalDavAgentConfig, ConfigError> {
    let defaults = CalDavAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(CalDavAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("CALDAV_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "CALDAV_TIMEOUT_MS",
        )?,
        allowlist: resolve_csv(
            env_opt("CALDAV_ALLOWLIST").as_deref(),
            toml.allowlist,
            defaults.allowlist,
        ),
        max_events: resolve_primitive(
            env_opt("CALDAV_MAX_EVENTS").as_deref(),
            toml.max_events,
            defaults.max_events,
            "CALDAV_MAX_EVENTS",
        )?,
        max_body_bytes: resolve_primitive(
            env_opt("CALDAV_MAX_BODY_BYTES").as_deref(),
            toml.max_body_bytes,
            defaults.max_body_bytes,
            "CALDAV_MAX_BODY_BYTES",
        )?,
    })
}

/// Parse the `[agents.x_timeline]` section into the agents-crate
/// [`XTimelineAgentConfig`].
pub fn parse_x_timeline(
    toml: Option<&crate::config::file::TomlXTimelineConfig>,
) -> Result<XTimelineAgentConfig, ConfigError> {
    let defaults = XTimelineAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(XTimelineAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("X_TIMELINE_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "X_TIMELINE_TIMEOUT_MS",
        )?,
        max_posts: resolve_primitive(
            env_opt("X_TIMELINE_MAX_POSTS").as_deref(),
            toml.max_posts,
            defaults.max_posts,
            "X_TIMELINE_MAX_POSTS",
        )?,
        allowlist: resolve_csv(
            env_opt("X_TIMELINE_ALLOWLIST").as_deref(),
            toml.allowlist.clone(),
            defaults.allowlist.clone(),
        ),
        cache_ttl_secs: resolve_primitive(
            env_opt("X_TIMELINE_CACHE_TTL_SECS").as_deref(),
            toml.cache_ttl_secs,
            defaults.cache_ttl_secs,
            "X_TIMELINE_CACHE_TTL_SECS",
        )?,
        base_url: resolve_opt_string(
            env_opt("X_TIMELINE_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
    })
}

/// Operator-side wrapper for the email integration (plan
/// 1791566269874).
///
/// Two `ServiceDef`s — `email_imap` and `email_smtp` — collect the
/// per-user credentials (host, port, tls_mode, username, password,
/// and an SMTP-only `from_address`). The protocol-level knobs
/// (timeout, body-size caps, recipient allow-list, and the
/// per-protocol hostname allow-lists) live in the agents-crate
/// [`EmailAgentConfig`], embedded here as [`Self::agent`] and
/// parsed straight from `[agents.email]`. This struct keeps only
/// the **operator-only** TLS-posture knobs: the setup probes
/// enforce them, the agents crate never reads them (the wire
/// clients refuse `tls_mode = "none"` unconditionally).
///
/// The IMAP / SMTP allow-list split lives on [`EmailAgentConfig`]
/// and is intentional: reads and writes have different blast
/// radii, so a permissive read posture (broad `imap_allowlist`)
/// cannot accidentally expose the write path (locked
/// `smtp_allowlist`), and the reverse posture stays meaningful.
#[derive(Debug, Clone)]
pub struct EmailConfig {
    /// Protocol-level knobs the wire clients and the email agents
    /// consume (timeout, caps, recipient allow-list, per-protocol
    /// hostname allow-lists).
    pub agent: EmailAgentConfig,
    /// When `true`, the IMAP probe accepts `tls_mode = "none"`.
    /// Off by default (RFC 3501 §3.4 — clear-text IMAP violates
    /// the MUST-NOT-USE-PLAINTEXT rule).
    pub allow_cleartext_imap: bool,
    /// When `true`, the SMTP probe accepts `tls_mode = "none"`.
    /// Off by default; only enabled for relay scenarios the
    /// operator controls.
    pub allow_cleartext_smtp: bool,
    /// When `true`, refuses self-signed certificates regardless
    /// of the user-supplied form. Defaults to `true` so a
    /// misconfigured vault cannot be coerced into trusting a
    /// MitM cert.
    pub strict_tls: bool,
}

impl Default for EmailConfig {
    fn default() -> Self {
        Self {
            agent: EmailAgentConfig::default(),
            // v1 refuses all attachment decodes; the envelope
            // surfaces metadata only.
            allow_cleartext_imap: false,
            allow_cleartext_smtp: false,
            strict_tls: true,
        }
    }
}

/// Parse the `[agents.email]` section into the operator [`EmailConfig`]
/// wrapper: the protocol knobs go to the embedded [`EmailAgentConfig`]
/// (via [`parse_email_agent`]), the three TLS-posture knobs stay
/// server-side.
///
/// Env `EMAIL_ALLOW_CLEARTEXT_IMAP` / `EMAIL_ALLOW_CLEARTEXT_SMTP` /
/// `EMAIL_STRICT_TLS`; TOML keys `allow_cleartext_imap` /
/// `allow_cleartext_smtp` / `strict_tls`.
pub fn parse_email(
    toml: Option<&crate::config::file::TomlEmailConfig>,
) -> Result<EmailConfig, ConfigError> {
    let defaults = EmailConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(EmailConfig {
        agent: parse_email_agent(Some(&toml))?,
        allow_cleartext_imap: resolve_primitive(
            env_opt("EMAIL_ALLOW_CLEARTEXT_IMAP").as_deref(),
            toml.allow_cleartext_imap,
            defaults.allow_cleartext_imap,
            "EMAIL_ALLOW_CLEARTEXT_IMAP",
        )?,
        allow_cleartext_smtp: resolve_primitive(
            env_opt("EMAIL_ALLOW_CLEARTEXT_SMTP").as_deref(),
            toml.allow_cleartext_smtp,
            defaults.allow_cleartext_smtp,
            "EMAIL_ALLOW_CLEARTEXT_SMTP",
        )?,
        strict_tls: resolve_primitive(
            env_opt("EMAIL_STRICT_TLS").as_deref(),
            toml.strict_tls,
            defaults.strict_tls,
            "EMAIL_STRICT_TLS",
        )?,
    })
}

/// Parse the protocol-level knobs of the `[agents.email]` section
/// into the agents-crate [`EmailAgentConfig`].
///
/// `allowlist` posture note: the IMAP allow-list governs *reads* —
/// what the user is allowed to fetch / search through the LLM —
/// while the SMTP allow-list governs *writes*. Operators who want
/// a permissive read posture (any public IMAP server, e.g. for a
/// personal-assistant use case) keep the IMAP list broad;
/// operators running a single corporate mailbox lock both lists to
/// that host. A common production posture is a broad IMAP list plus
/// `smtp_allowlist = ["smtp.corporate.example"]` so the user can
/// only send through the corporate gateway, never through an
/// arbitrary open relay.
///
/// Env `EMAIL_TIMEOUT_MS` / `EMAIL_IMAP_ALLOWLIST` /
/// `EMAIL_SMTP_ALLOWLIST` / `EMAIL_MAX_MESSAGES` /
/// `EMAIL_MAX_BODY_BYTES` / `EMAIL_MAX_ATTACHMENT_BYTES` /
/// `EMAIL_RECIPIENT_ALLOWLIST` / `EMAIL_DEFAULT_PROBE_HELO`; the
/// matching TOML keys live under `[agents.email]`.
fn parse_email_agent(
    toml: Option<&crate::config::file::TomlEmailConfig>,
) -> Result<EmailAgentConfig, ConfigError> {
    let defaults = EmailAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(EmailAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("EMAIL_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "EMAIL_TIMEOUT_MS",
        )?,
        imap_allowlist: resolve_csv(
            env_opt("EMAIL_IMAP_ALLOWLIST").as_deref(),
            toml.imap_allowlist,
            defaults.imap_allowlist,
        ),
        smtp_allowlist: resolve_csv(
            env_opt("EMAIL_SMTP_ALLOWLIST").as_deref(),
            toml.smtp_allowlist,
            defaults.smtp_allowlist,
        ),
        max_messages_per_call: resolve_primitive(
            env_opt("EMAIL_MAX_MESSAGES").as_deref(),
            toml.max_messages_per_call,
            defaults.max_messages_per_call,
            "EMAIL_MAX_MESSAGES",
        )?,
        max_body_bytes: resolve_primitive(
            env_opt("EMAIL_MAX_BODY_BYTES").as_deref(),
            toml.max_body_bytes,
            defaults.max_body_bytes,
            "EMAIL_MAX_BODY_BYTES",
        )?,
        max_attachment_bytes: resolve_primitive(
            env_opt("EMAIL_MAX_ATTACHMENT_BYTES").as_deref(),
            toml.max_attachment_bytes,
            defaults.max_attachment_bytes,
            "EMAIL_MAX_ATTACHMENT_BYTES",
        )?,
        recipient_allowlist: resolve_csv(
            env_opt("EMAIL_RECIPIENT_ALLOWLIST").as_deref(),
            toml.recipient_allowlist,
            defaults.recipient_allowlist,
        ),
        default_probe_helo: resolve_opt_string(
            env_opt("EMAIL_DEFAULT_PROBE_HELO").as_deref(),
            toml.default_probe_helo.as_deref(),
        )
        .unwrap_or_else(|| defaults.default_probe_helo.clone()),
    })
}

/// Parse the `[agents.github]` section into [`GithubAgentConfig`].
///
/// The per-user personal access token is NOT part of this config —
/// it lives in the per-user vault under the `github` service id.
/// These are the operator knobs only.
pub fn parse_github(
    toml: Option<&crate::config::file::TomlGithubConfig>,
) -> Result<GithubAgentConfig, ConfigError> {
    let defaults = GithubAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(GithubAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("GITHUB_AGENT_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "GITHUB_AGENT_TIMEOUT_MS",
        )?,
        max_items: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_ITEMS").as_deref(),
            toml.max_items,
            defaults.max_items,
            "GITHUB_AGENT_MAX_ITEMS",
        )?,
        max_body_bytes: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_BODY_BYTES").as_deref(),
            toml.max_body_bytes,
            defaults.max_body_bytes,
            "GITHUB_AGENT_MAX_BODY_BYTES",
        )?,
        cache_ttl_secs: resolve_primitive(
            env_opt("GITHUB_AGENT_CACHE_TTL_SECS").as_deref(),
            toml.cache_ttl_secs,
            defaults.cache_ttl_secs,
            "GITHUB_AGENT_CACHE_TTL_SECS",
        )?,
        cache_persist_ttl_secs: resolve_primitive(
            env_opt("GITHUB_AGENT_CACHE_PERSIST_TTL_SECS").as_deref(),
            toml.cache_persist_ttl_secs,
            defaults.cache_persist_ttl_secs,
            "GITHUB_AGENT_CACHE_PERSIST_TTL_SECS",
        )?,
        allowlist: resolve_csv(
            env_opt("GITHUB_AGENT_ALLOWLIST").as_deref(),
            toml.allowlist,
            defaults.allowlist,
        ),
        base_url: resolve_opt_string(
            env_opt("GITHUB_AGENT_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
        max_accounts: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_ACCOUNTS").as_deref(),
            toml.max_accounts,
            defaults.max_accounts,
            "GITHUB_AGENT_MAX_ACCOUNTS",
        )?,
        aggregate_concurrency: resolve_primitive(
            env_opt("GITHUB_AGENT_AGGREGATE_CONCURRENCY").as_deref(),
            toml.aggregate_concurrency,
            defaults.aggregate_concurrency,
            "GITHUB_AGENT_AGGREGATE_CONCURRENCY",
        )?,
        max_patch_bytes: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_PATCH_BYTES").as_deref(),
            toml.max_patch_bytes,
            defaults.max_patch_bytes,
            "GITHUB_AGENT_MAX_PATCH_BYTES",
        )?,
        max_diff_bytes: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_DIFF_BYTES").as_deref(),
            toml.max_diff_bytes,
            defaults.max_diff_bytes,
            "GITHUB_AGENT_MAX_DIFF_BYTES",
        )?,
        max_tree_entries: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_TREE_ENTRIES").as_deref(),
            toml.max_tree_entries,
            defaults.max_tree_entries,
            "GITHUB_AGENT_MAX_TREE_ENTRIES",
        )?,
        max_files_pages: resolve_primitive(
            env_opt("GITHUB_AGENT_MAX_FILES_PAGES").as_deref(),
            toml.max_files_pages,
            defaults.max_files_pages,
            "GITHUB_AGENT_MAX_FILES_PAGES",
        )?,
    })
}

/// Parse the `[agents.local_fs]` section into [`LocalFsAgentConfig`]
/// the read-only
/// `local_list_files` / `local_read_file` tools plus, behind the
/// `local-write-agent` cargo feature, the sandboxed
/// `local_write_file` / `local_edit_file` write tools — all
/// confined to `allowed_roots`.
///
/// The sandbox is fail-closed: an empty `allowed_roots` disables
/// the feature (the descriptor table refuses to register the
/// agents), and every path is canonicalised and confined to a
/// canonical root before any access.
pub fn parse_local_fs(
    toml: Option<&crate::config::file::TomlLocalFsConfig>,
) -> Result<LocalFsAgentConfig, ConfigError> {
    let defaults = LocalFsAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    let roots_csv = resolve_csv(
        env_opt("LOCAL_FS_ALLOWED_ROOTS").as_deref(),
        toml.allowed_roots,
        Vec::new(),
    );
    Ok(LocalFsAgentConfig {
        allowed_roots: roots_csv
            .into_iter()
            .map(std::path::PathBuf::from)
            .collect(),
        max_file_bytes: resolve_primitive(
            env_opt("LOCAL_FS_MAX_FILE_BYTES").as_deref(),
            toml.max_file_bytes,
            defaults.max_file_bytes,
            "LOCAL_FS_MAX_FILE_BYTES",
        )?,
        max_total_bytes: resolve_primitive(
            env_opt("LOCAL_FS_MAX_TOTAL_BYTES").as_deref(),
            toml.max_total_bytes,
            defaults.max_total_bytes,
            "LOCAL_FS_MAX_TOTAL_BYTES",
        )?,
        max_files: resolve_primitive(
            env_opt("LOCAL_FS_MAX_FILES").as_deref(),
            toml.max_files,
            defaults.max_files,
            "LOCAL_FS_MAX_FILES",
        )?,
        follow_symlinks: resolve_primitive(
            env_opt("LOCAL_FS_FOLLOW_SYMLINKS").as_deref(),
            toml.follow_symlinks,
            defaults.follow_symlinks,
            "LOCAL_FS_FOLLOW_SYMLINKS",
        )?,
        max_write_bytes: resolve_primitive(
            env_opt("LOCAL_FS_MAX_WRITE_BYTES").as_deref(),
            toml.max_write_bytes,
            defaults.max_write_bytes,
            "LOCAL_FS_MAX_WRITE_BYTES",
        )?,
        skip_dirs: resolve_csv(
            env_opt("LOCAL_FS_SKIP_DIRS").as_deref(),
            toml.skip_dirs,
            defaults.skip_dirs,
        ),
        detect_project_dirs: resolve_primitive(
            env_opt("LOCAL_FS_DETECT_PROJECT_DIRS").as_deref(),
            toml.detect_project_dirs,
            defaults.detect_project_dirs,
            "LOCAL_FS_DETECT_PROJECT_DIRS",
        )?,
    })
}

/// Parse the `[agents.local_exec]` section into
/// [`LocalExecAgentConfig`]  — run one
/// allowlisted command (no shell) inside the
/// `[agents.local_fs].allowed_roots` sandbox.
///
/// The sandbox roots are shared with local-fs; the exec-specific
/// knobs live here. The agent is only registered when the
/// `local-exec-agent` cargo feature is on (part of `all-agents`)
/// AND `local_fs.allowed_roots` is non-empty (or `[sandboxes]`
/// enabled).
pub fn parse_local_exec(
    toml: Option<&crate::config::file::TomlLocalExecConfig>,
) -> Result<LocalExecAgentConfig, ConfigError> {
    let defaults = LocalExecAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    let mut git_write_verbs = resolve_csv(
        env_opt("LOCAL_EXEC_GIT_WRITE_VERBS").as_deref(),
        toml.git_write_verbs,
        defaults.git_write_verbs,
    );
    git_write_verbs.retain(|v| ALLOWABLE_GIT_WRITE_VERBS.contains(&v.as_str()));
    Ok(LocalExecAgentConfig {
        allowed_commands: resolve_csv(
            env_opt("LOCAL_EXEC_ALLOWED_COMMANDS").as_deref(),
            toml.allowed_commands,
            defaults.allowed_commands,
        ),
        timeout_ms: resolve_primitive(
            env_opt("LOCAL_EXEC_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "LOCAL_EXEC_TIMEOUT_MS",
        )?,
        max_output_bytes: resolve_primitive(
            env_opt("LOCAL_EXEC_MAX_OUTPUT_BYTES").as_deref(),
            toml.max_output_bytes,
            defaults.max_output_bytes,
            "LOCAL_EXEC_MAX_OUTPUT_BYTES",
        )?,
        output_tail_bytes: resolve_primitive(
            env_opt("LOCAL_EXEC_OUTPUT_TAIL_BYTES").as_deref(),
            toml.output_tail_bytes,
            defaults.output_tail_bytes,
            "LOCAL_EXEC_OUTPUT_TAIL_BYTES",
        )?,
        git_write_verbs,
    })
}
/// Parse the `[agents.mcp]` section into [`McpAgentConfig`] (plan
/// 1796030114001). This module owns the TOML / env parsing,
/// including reading the per-server bearer token from its
/// `token_env` env var (the token itself never lands in the TOML
/// mirror).
pub fn parse_mcp(
    toml: Option<&crate::config::file::TomlMcpConfig>,
) -> Result<McpAgentConfig, ConfigError> {
    let defaults = McpAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();

    // `servers` is a list of structs: TOML carries it natively,
    // the env override is a JSON array of the same shape
    // (`MCP_SERVERS='[{"name":"sandbox","url":"https://…"}]'`).
    let servers_toml: Option<Vec<nagent_agents::McpServerConfig>> = toml
        .servers
        .map(|servers| {
            servers
                .into_iter()
                .map(mcp_server_from_toml)
                .collect::<Result<Vec<_>, ConfigError>>()
        })
        .transpose()?;
    let servers_env: Option<Vec<nagent_agents::McpServerConfig>> = match env_opt("MCP_SERVERS") {
        Some(raw) => {
            let parsed: Vec<crate::config::file::TomlMcpServer> = serde_json::from_str(&raw)
                .map_err(|e| ConfigError::Invalid(format!("MCP_SERVERS is not valid JSON: {e}")))?;
            Some(
                parsed
                    .into_iter()
                    .map(mcp_server_from_toml)
                    .collect::<Result<Vec<_>, ConfigError>>()?,
            )
        }
        None => None,
    };
    let servers = servers_env.or(servers_toml).unwrap_or_default();

    Ok(McpAgentConfig {
        servers,
        allowlist: resolve_csv(
            env_opt("MCP_ALLOWLIST").as_deref(),
            toml.allowlist,
            Vec::new(),
        ),
        allow_public: resolve_primitive(
            env_opt("MCP_ALLOW_PUBLIC").as_deref(),
            toml.allow_public,
            defaults.allow_public,
            "MCP_ALLOW_PUBLIC",
        )?,
        connect_timeout_ms: resolve_primitive(
            env_opt("MCP_CONNECT_TIMEOUT_MS").as_deref(),
            toml.connect_timeout_ms,
            defaults.connect_timeout_ms,
            "MCP_CONNECT_TIMEOUT_MS",
        )?,
        call_timeout_ms: resolve_primitive(
            env_opt("MCP_CALL_TIMEOUT_MS").as_deref(),
            toml.call_timeout_ms,
            defaults.call_timeout_ms,
            "MCP_CALL_TIMEOUT_MS",
        )?,
        schema_cache_secs: resolve_primitive(
            env_opt("MCP_SCHEMA_CACHE_SECS").as_deref(),
            toml.schema_cache_secs,
            defaults.schema_cache_secs,
            "MCP_SCHEMA_CACHE_SECS",
        )?,
        max_output_bytes: resolve_primitive(
            env_opt("MCP_MAX_OUTPUT_BYTES").as_deref(),
            toml.max_output_bytes,
            defaults.max_output_bytes,
            "MCP_MAX_OUTPUT_BYTES",
        )?,
        max_schema_bytes: resolve_primitive(
            env_opt("MCP_MAX_SCHEMA_BYTES").as_deref(),
            toml.max_schema_bytes,
            defaults.max_schema_bytes,
            "MCP_MAX_SCHEMA_BYTES",
        )?,
        max_servers_per_user: resolve_primitive(
            env_opt("MCP_MAX_SERVERS_PER_USER").as_deref(),
            toml.max_servers_per_user,
            defaults.max_servers_per_user,
            "MCP_MAX_SERVERS_PER_USER",
        )?,
    })
}

/// Parse the `[agents.metrics]` section into [`MetricsAgentConfig`]
/// (HL13). Egress policy ONLY — endpoint URLs and mTLS material are
/// per-user vault config and deliberately have no field here.
pub fn parse_metrics(
    toml: Option<&crate::config::file::TomlMetricsConfig>,
) -> Result<MetricsAgentConfig, ConfigError> {
    let defaults = MetricsAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(MetricsAgentConfig {
        allowlist: resolve_csv(
            env_opt("METRICS_ALLOWLIST").as_deref(),
            toml.allowlist,
            Vec::new(),
        ),
        allow_public: resolve_primitive(
            env_opt("METRICS_ALLOW_PUBLIC").as_deref(),
            toml.allow_public,
            defaults.allow_public,
            "METRICS_ALLOW_PUBLIC",
        )?,
        max_endpoints: resolve_primitive(
            env_opt("METRICS_MAX_ENDPOINTS").as_deref(),
            toml.max_endpoints,
            defaults.max_endpoints,
            "METRICS_MAX_ENDPOINTS",
        )?,
        timeout_ms: resolve_primitive(
            env_opt("METRICS_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "METRICS_TIMEOUT_MS",
        )?,
        max_response_bytes: resolve_primitive(
            env_opt("METRICS_MAX_RESPONSE_BYTES").as_deref(),
            toml.max_response_bytes,
            defaults.max_response_bytes,
            "METRICS_MAX_RESPONSE_BYTES",
        )?,
    })
}

/// Slug validation for a server name — the name lands in the agent
/// prefix `mcp_<name>_…`, so it must stay URL- and tool-name-safe.
pub fn is_valid_mcp_server_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > 41 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Convert one TOML server entry into the agents-crate config,
/// resolving `token_env` against the process environment. A
/// missing env var is a boot-time config error (the var NAME is
/// reported, never a value).
fn mcp_server_from_toml(
    s: crate::config::file::TomlMcpServer,
) -> Result<nagent_agents::McpServerConfig, ConfigError> {
    if !is_valid_mcp_server_name(&s.name) {
        return Err(ConfigError::Invalid(format!(
            "[agents.mcp] server name `{}` is not a valid slug (1-41 chars, \
             starts with a lowercase letter or digit, then [a-z0-9-_])",
            s.name
        )));
    }
    let token = match &s.token_env {
        Some(var) => {
            let raw = env_opt(var).ok_or_else(|| {
                ConfigError::Invalid(format!(
                    "[agents.mcp] server `{}` references token_env `{var}` but that env var is not set",
                    s.name
                ))
            })?;
            if raw.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "[agents.mcp] server `{}` token_env `{var}` is set but empty",
                    s.name
                )));
            }
            Some(secrecy::SecretString::from(raw))
        }
        None => None,
    };
    Ok(nagent_agents::McpServerConfig {
        name: s.name,
        url: s.url,
        token,
        tool_allowlist: s.tool_allowlist.unwrap_or_default(),
        host_allowlist: s.host_allowlist.unwrap_or_default(),
        enabled: s.enabled.unwrap_or(true),
    })
}

#[cfg(test)]
mod github_config_tests {
    use super::*;

    #[test]
    fn github_defaults_match_docs() {
        // The defaults documented in docs/integrations/github.md
        // and README.md's env matrix.
        let cfg = GithubAgentConfig::default();
        assert_eq!(cfg.timeout_ms, 10_000);
        assert_eq!(cfg.max_items, 100);
        assert_eq!(cfg.max_body_bytes, 65_536);
        assert_eq!(cfg.cache_ttl_secs, 60);
        assert_eq!(cfg.cache_persist_ttl_secs, 3_600);
        assert_eq!(cfg.allowlist, vec!["api.github.com".to_string()]);
        assert_eq!(cfg.base_url, "https://api.github.com");
        assert_eq!(cfg.max_accounts, 8);
        assert_eq!(cfg.aggregate_concurrency, 4);
        assert_eq!(cfg.max_patch_bytes, 8 * 1024);
        assert_eq!(cfg.max_diff_bytes, 256 * 1024);
        assert_eq!(cfg.max_tree_entries, 2_000);
        assert_eq!(cfg.max_files_pages, 3);
    }

    #[test]
    fn github_from_env_with_toml_prefers_toml_over_default() {
        // No env vars set in the test process for these keys
        // (resolve_primitive reads the real env; the GITHUB_AGENT_*
        // vars are not set by the test harness), so the TOML
        // values win over the defaults.
        let toml = crate::config::file::TomlGithubConfig {
            timeout_ms: Some(7_000),
            max_items: Some(25),
            max_body_bytes: Some(1_024),
            cache_ttl_secs: Some(0),
            cache_persist_ttl_secs: Some(120),
            allowlist: Some(vec!["ghes.example.com".to_string()]),
            base_url: Some("https://ghes.example.com/api/v3".to_string()),
            max_accounts: Some(3),
            aggregate_concurrency: Some(2),
            max_patch_bytes: Some(1_024),
            max_diff_bytes: Some(4_096),
            max_tree_entries: Some(50),
            max_files_pages: Some(2),
        };
        let cfg = parse_github(Some(&toml)).expect("parses");
        assert_eq!(cfg.timeout_ms, 7_000);
        assert_eq!(cfg.max_items, 25);
        assert_eq!(cfg.max_body_bytes, 1_024);
        assert_eq!(cfg.cache_ttl_secs, 0);
        assert_eq!(cfg.cache_persist_ttl_secs, 120);
        assert_eq!(cfg.allowlist, vec!["ghes.example.com".to_string()]);
        assert_eq!(cfg.base_url, "https://ghes.example.com/api/v3");
        assert_eq!(cfg.max_accounts, 3);
        assert_eq!(cfg.aggregate_concurrency, 2);
        assert_eq!(cfg.max_patch_bytes, 1_024);
        assert_eq!(cfg.max_diff_bytes, 4_096);
        assert_eq!(cfg.max_tree_entries, 50);
        assert_eq!(cfg.max_files_pages, 2);
    }

    #[test]
    fn agent_config_carries_github_section() {
        let cfg = AgentConfig::from_env_with_toml(None).expect("defaults parse");
        assert_eq!(cfg.github.base_url, "https://api.github.com");
    }
}

/// Parse the `[agents.shortcut]` section into [`ShortcutAgentConfig`]
///
/// The per-user API token is NOT part of this config — it lives in
/// the per-user vault under the `shortcut` service id. These are the
/// operator knobs only.
pub fn parse_shortcut(
    toml: Option<&crate::config::file::TomlShortcutConfig>,
) -> Result<ShortcutAgentConfig, ConfigError> {
    let defaults = ShortcutAgentConfig::default();
    let toml = toml.cloned().unwrap_or_default();
    Ok(ShortcutAgentConfig {
        timeout_ms: resolve_primitive(
            env_opt("SHORTCUT_AGENT_TIMEOUT_MS").as_deref(),
            toml.timeout_ms,
            defaults.timeout_ms,
            "SHORTCUT_AGENT_TIMEOUT_MS",
        )?,
        max_items: resolve_primitive(
            env_opt("SHORTCUT_AGENT_MAX_ITEMS").as_deref(),
            toml.max_items,
            defaults.max_items,
            "SHORTCUT_AGENT_MAX_ITEMS",
        )?,
        max_body_bytes: resolve_primitive(
            env_opt("SHORTCUT_AGENT_MAX_BODY_BYTES").as_deref(),
            toml.max_body_bytes,
            defaults.max_body_bytes,
            "SHORTCUT_AGENT_MAX_BODY_BYTES",
        )?,
        cache_ttl_secs: resolve_primitive(
            env_opt("SHORTCUT_AGENT_CACHE_TTL_SECS").as_deref(),
            toml.cache_ttl_secs,
            defaults.cache_ttl_secs,
            "SHORTCUT_AGENT_CACHE_TTL_SECS",
        )?,
        allowlist: resolve_csv(
            env_opt("SHORTCUT_AGENT_ALLOWLIST").as_deref(),
            toml.allowlist,
            defaults.allowlist,
        ),
        base_url: resolve_opt_string(
            env_opt("SHORTCUT_AGENT_BASE_URL").as_deref(),
            toml.base_url.as_deref(),
        )
        .unwrap_or_else(|| defaults.base_url.clone()),
        backlog_query: resolve_opt_string(
            env_opt("SHORTCUT_AGENT_BACKLOG_QUERY").as_deref(),
            toml.backlog_query.as_deref(),
        )
        .unwrap_or_else(|| defaults.backlog_query.clone()),
    })
}

#[cfg(test)]
mod shortcut_config_tests {
    use super::*;

    #[test]
    fn shortcut_defaults_match_docs() {
        // The defaults documented in docs/integrations/shortcut.md
        // and README.md's env matrix.
        let cfg = ShortcutAgentConfig::default();
        assert_eq!(cfg.timeout_ms, 10_000);
        assert_eq!(cfg.max_items, 200);
        assert_eq!(cfg.max_body_bytes, 65_536);
        assert_eq!(cfg.cache_ttl_secs, 60);
        assert_eq!(cfg.allowlist, vec!["api.app.shortcut.com".to_string()]);
        assert_eq!(cfg.base_url, "https://api.app.shortcut.com/api/v3");
        assert_eq!(cfg.backlog_query, "is:story is:backlog !is:archived");
    }

    #[test]
    fn shortcut_from_env_with_toml_prefers_toml_over_default() {
        // No env vars set in the test process for these keys, so
        // the TOML values win over the defaults.
        let toml = crate::config::file::TomlShortcutConfig {
            timeout_ms: Some(7_000),
            max_items: Some(25),
            max_body_bytes: Some(1_024),
            cache_ttl_secs: Some(0),
            allowlist: Some(vec!["shortcut.example.com".to_string()]),
            base_url: Some("https://shortcut.example.com/api/v3".to_string()),
            backlog_query: Some("is:story is:unstarted".to_string()),
        };
        let cfg = parse_shortcut(Some(&toml)).expect("parses");
        assert_eq!(cfg.timeout_ms, 7_000);
        assert_eq!(cfg.max_items, 25);
        assert_eq!(cfg.max_body_bytes, 1_024);
        assert_eq!(cfg.cache_ttl_secs, 0);
        assert_eq!(cfg.allowlist, vec!["shortcut.example.com".to_string()]);
        assert_eq!(cfg.base_url, "https://shortcut.example.com/api/v3");
        assert_eq!(cfg.backlog_query, "is:story is:unstarted");
    }

    #[test]
    fn agent_config_carries_shortcut_section() {
        let cfg = AgentConfig::from_env_with_toml(None).expect("defaults parse");
        assert_eq!(cfg.shortcut.base_url, "https://api.app.shortcut.com/api/v3");
    }
}

#[cfg(test)]
mod local_fs_config_tests {
    use super::*;

    #[test]
    fn local_fs_defaults_match_docs() {
        let cfg = LocalFsAgentConfig::default();
        assert!(cfg.allowed_roots.is_empty(), "empty = feature disabled");
        assert_eq!(cfg.max_file_bytes, 256 * 1024);
        assert_eq!(cfg.max_total_bytes, 2 * 1024 * 1024);
        assert_eq!(cfg.max_files, 500);
        assert!(!cfg.follow_symlinks);
        assert_eq!(cfg.max_write_bytes, 256 * 1024);
        assert!(cfg.skip_dirs.is_empty());
        assert!(cfg.detect_project_dirs);
    }

    #[test]
    fn local_fs_from_env_with_toml_prefers_toml_over_default() {
        let toml = crate::config::file::TomlLocalFsConfig {
            allowed_roots: Some(vec!["/srv/repos".to_string(), "/home/alice".to_string()]),
            max_file_bytes: Some(1_024),
            max_total_bytes: Some(4_096),
            max_files: Some(50),
            follow_symlinks: Some(true),
            max_write_bytes: Some(8_192),
            skip_dirs: Some(vec!["dist".to_string()]),
            detect_project_dirs: Some(false),
        };
        let cfg = parse_local_fs(Some(&toml)).expect("parses");
        assert_eq!(
            cfg.allowed_roots,
            vec![
                std::path::PathBuf::from("/srv/repos"),
                std::path::PathBuf::from("/home/alice")
            ]
        );
        assert_eq!(cfg.max_file_bytes, 1_024);
        assert_eq!(cfg.max_total_bytes, 4_096);
        assert_eq!(cfg.max_files, 50);
        assert!(cfg.follow_symlinks);
        assert_eq!(cfg.max_write_bytes, 8_192);
        assert_eq!(cfg.skip_dirs, vec!["dist".to_string()]);
        assert!(!cfg.detect_project_dirs);
    }

    #[test]
    fn agent_config_carries_local_fs_section() {
        let cfg = AgentConfig::from_env_with_toml(None).expect("defaults parse");
        assert!(cfg.local_fs.allowed_roots.is_empty());
        assert_eq!(cfg.local_fs.max_files, 500);
    }

    #[test]
    fn local_exec_defaults_match_docs() {
        let cfg = LocalExecAgentConfig::default();
        assert_eq!(
            cfg.allowed_commands,
            nagent_agents::DEV_LOOP_ALLOWED_COMMANDS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(cfg.timeout_ms, 60_000);
        assert_eq!(cfg.max_output_bytes, 64 * 1024);
        assert_eq!(cfg.output_tail_bytes, 16 * 1024);
        assert!(cfg.git_write_verbs.is_empty());
    }

    #[test]
    fn local_exec_git_write_verbs_drop_unknown_and_remote_verbs() {
        let toml = crate::config::file::TomlLocalExecConfig {
            git_write_verbs: Some(vec![
                "commit".to_string(),
                "push".to_string(),
                "nonsense".to_string(),
            ]),
            ..Default::default()
        };
        let cfg = parse_local_exec(Some(&toml)).expect("parses");
        assert_eq!(cfg.git_write_verbs, vec!["commit".to_string()]);
    }

    #[test]
    fn local_exec_from_env_with_toml_prefers_toml_over_default() {
        let toml = crate::config::file::TomlLocalExecConfig {
            allowed_commands: Some(vec!["cargo".to_string(), "rg".to_string()]),
            timeout_ms: Some(5_000),
            max_output_bytes: Some(8_192),
            output_tail_bytes: Some(1_024),
            ..Default::default()
        };
        let cfg = parse_local_exec(Some(&toml)).expect("parses");
        assert_eq!(cfg.allowed_commands, vec!["cargo", "rg"]);
        assert_eq!(cfg.timeout_ms, 5_000);
        assert_eq!(cfg.max_output_bytes, 8_192);
        assert_eq!(cfg.output_tail_bytes, 1_024);
    }

    #[test]
    fn agent_config_carries_local_exec_section() {
        let cfg = AgentConfig::from_env_with_toml(None).expect("defaults parse");
        assert_eq!(cfg.local_exec.timeout_ms, 60_000);
        assert_eq!(
            cfg.local_exec.allowed_commands.len(),
            nagent_agents::DEV_LOOP_ALLOWED_COMMANDS.len()
        );
    }
}
