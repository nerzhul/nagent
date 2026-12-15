//! `agents` — `[agents]` section + per-agent sub-configs.
//!
//! Each per-agent sub-config (web fetch, weather, etc.) is a sibling
//! struct; the static factory table that turns a `&AgentConfig` into a
//! concrete agent instance lives in [`crate::agents::registry`].

use crate::config::file::TomlAgentConfig;
use crate::config::{ConfigError, env_opt, resolve_csv, resolve_opt_string, resolve_primitive};
use nagent_agents::{ALLOWABLE_GIT_WRITE_VERBS, DEV_LOOP_ALLOWED_COMMANDS};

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
    pub web_fetch: WebFetchConfig,
    /// WeatherAPI.com credentials for the `get_weather` agent. The
    /// agent refuses to run when `api_key` is empty — register at
    /// <https://www.weatherapi.com/> for a free key.
    pub weather: WeatherConfig,
    /// Knobs for the `unit_convert` agent. Empty by default (the agent
    /// has no API key and a sensible default timeout/base URL).
    pub unit_convert: UnitConvertConfig,
    /// Knobs for the `wikipedia` agent. Empty by default (no API key,
    /// only a `User-Agent` header is required by Wikimedia).
    pub wikipedia: WikipediaConfig,
    /// Knobs for the `dictionary` agent (no API key — anonymous
    /// Free Dictionary API).
    pub dictionary: DictionaryConfig,
    /// Knobs for the `get_stock` agent (no API key — anonymous
    /// Yahoo Finance fallback).
    pub stock: StockConfig,
    /// Knobs for the `read_document` agent (server-bound doc
    /// access via the `DocumentSource` trait). The agent itself
    /// is auto-registered when the master `[agents].enabled`
    /// switch is on AND `[documents].enabled = true` produced a
    /// `DocumentStore` at boot — no separate
    /// `read_document_enabled` flag. The TOML field is kept
    /// around for the per-agent knobs (timeout, max chars) but
    /// the historical `read_document_enabled = true` line is
    /// silently ignored.
    pub read_document: ReadDocumentConfig,
    /// Knobs for the CalDAV plugin (plan 1790963194218). v1
    /// exposes three LLM tools (`caldav_list_events`,
    /// `caldav_get_event`, `caldav_create_event`) and a
    /// setup-only HTTP probe endpoint; the field is always
    /// parsed; the actual agents are only registered when the
    /// `caldav-agent` cargo feature is on.
    pub caldav: CalDavConfig,
    /// Knobs for the X timeline agent (plan 1790695073418). The
    /// field is always parsed; the actual agent is only
    /// registered when the `x-agent` cargo feature is on.
    pub x_timeline: XTimelineConfig,
    /// Knobs for the four `memory_*` agents (plan 1791267136806).
    /// The field is always parsed; the actual agents are only
    /// registered when the `memory-agent` cargo feature is on.
    pub memory: MemoryConfig,
    /// Knobs for the skills subsystem (plan 1796053196518 phase 2).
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
    pub github: GithubConfig,
    /// Knobs for the ten read-only `shortcut_*` agents (plan
    /// 1795597719369). The field is always parsed; the actual
    /// agents are only registered when the `shortcut-agent` cargo
    /// feature is on.
    pub shortcut: ShortcutConfig,
    /// Knobs for the `local_list_files` / `local_read_file` agents
    /// (plan 1795894436141 residual §2). The field is always
    /// parsed; the actual agents are only registered when the
    /// `local-fs-agent` cargo feature is on AND `allowed_roots` is
    /// non-empty (empty = feature disabled).
    pub local_fs: LocalFsConfig,
    /// Knobs for the `local_exec` agent (plan 1796022909851 gap G1).
    /// Always parsed; the agent is only registered when the
    /// `local-exec-agent` cargo feature is on (part of `all-agents`)
    /// AND `local_fs.allowed_roots` is non-empty (or `[sandboxes]` is
    /// enabled).
    pub local_exec: LocalExecConfig,
    /// Knobs for the `mcp_*` agents (plan 1796030114001) — remote
    /// MCP servers. Always parsed; registration only happens when
    /// the `mcp-agent` cargo feature is on.
    pub mcp: McpConfig,
    /// Dev-sandbox exec policy (plan 1796759253278). Not parsed from
    /// `[agents]` — the top-level `[sandboxes]` section is not in
    /// scope of `from_env_with_toml` here, so `Config::from_env_with_toml`
    /// fills this field in after resolving `[sandboxes]`.
    pub sandboxes: nagent_agents::SandboxAgentConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            web_fetch: WebFetchConfig::default(),
            weather: WeatherConfig::default(),
            unit_convert: UnitConvertConfig::default(),
            wikipedia: WikipediaConfig::default(),
            dictionary: DictionaryConfig::default(),
            stock: StockConfig::default(),
            read_document: ReadDocumentConfig::default(),
            caldav: CalDavConfig::default(),
            x_timeline: XTimelineConfig::default(),
            memory: MemoryConfig::default(),
            skills: SkillsConfig::default(),
            email: EmailConfig::default(),
            github: GithubConfig::default(),
            shortcut: ShortcutConfig::default(),
            local_fs: LocalFsConfig::default(),
            local_exec: LocalExecConfig::default(),
            mcp: McpConfig::default(),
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
            web_fetch: WebFetchConfig::from_env_with_toml(toml.web_fetch.as_ref())?,
            weather: WeatherConfig::from_env_with_toml(toml.get_weather.as_ref())?,
            unit_convert: UnitConvertConfig::from_env_with_toml(toml.unit_convert.as_ref())?,
            wikipedia: WikipediaConfig::from_env_with_toml(toml.wikipedia.as_ref())?,
            dictionary: DictionaryConfig::from_env_with_toml(toml.dictionary.as_ref())?,
            stock: StockConfig::from_env_with_toml(toml.stock.as_ref())?,
            read_document: ReadDocumentConfig::from_env_with_toml(toml.read_document.as_ref())?,
            caldav: CalDavConfig::from_env_with_toml(toml.caldav.as_ref())?,
            x_timeline: XTimelineConfig::from_env_with_toml(toml.x_timeline.as_ref())?,
            memory: MemoryConfig::from_env_with_toml(toml.memory.as_ref())?,
            // Filled in by `Config::from_env_with_toml` after the
            // top-level `[skills]` section is resolved (same pattern
            // as `sandboxes`).
            skills: SkillsConfig::default(),
            email: EmailConfig::from_env_with_toml(toml.email.as_ref())?,
            github: GithubConfig::from_env_with_toml(toml.github.as_ref())?,
            shortcut: ShortcutConfig::from_env_with_toml(toml.shortcut.as_ref())?,
            local_fs: LocalFsConfig::from_env_with_toml(toml.local_fs.as_ref())?,
            local_exec: LocalExecConfig::from_env_with_toml(toml.local_exec.as_ref())?,
            mcp: McpConfig::from_env_with_toml(toml.mcp.as_ref())?,
            // Filled in by `Config::from_env_with_toml` after
            // `[sandboxes]` is resolved (the `[agents]` TOML section
            // does not see it).
            sandboxes: nagent_agents::SandboxAgentConfig::default(),
        })
    }
}

/// Knobs for the four `memory_*` agents (plan 1791267136806).
///
/// The `[agents.memory]` table only exposes `recalled_top_k` — a
/// single cap that bounds the number of rows the LLM ever sees in
/// one round. A larger config surface (per-call `limit`, throttling
/// window, etc.) is reserved for a follow-up plan once we have
/// usage data on the auto-prompt size.
#[derive(Debug, Clone)]
pub struct MemoryConfig {
    /// Maximum number of decrypted rows the `memory_recall` agent
    /// returns in one call. The repository already caps at
    /// `nagent_db::memories::RECALL_HARD_LIMIT = 64`; this knob
    /// trims it further so the LLM only sees a digestable slice.
    /// Env var `MEMORY_TOP_K`, TOML key
    /// `[agents.memory].recalled_top_k`. Default of `10` mirrors
    /// the plan §1.4.
    pub recalled_top_k: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self { recalled_top_k: 10 }
    }
}

impl MemoryConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlMemoryConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            recalled_top_k: resolve_primitive(
                env_opt("MEMORY_TOP_K").as_deref(),
                toml.recalled_top_k,
                defaults.recalled_top_k,
                "MEMORY_TOP_K",
            )?
            .clamp(1, 64),
        })
    }
}

/// Knobs for the skills subsystem (plan 1796053196518 phase 2).
/// Parsed from the top-level `[skills]` section (not `[agents]`);
/// env vars win over TOML, defaults last.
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

/// Sandbox and transfer knobs for the `web_fetch` agent.
#[derive(Debug, Clone)]
pub struct WebFetchConfig {
    /// When `true`, the agent is allowed to connect to public IP
    /// ranges. Loopback and private (RFC1918 / ULA) addresses are
    /// still blocked as SSRF protection. Default: `false`.
    pub allow_public: bool,
    /// Hostname allow-list (suffix match, case-insensitive). When
    /// non-empty, takes precedence over `allow_public` and only the
    /// listed hosts (or their subdomains, for `*.foo` entries) may be
    /// fetched. Default: empty.
    pub allowlist: Vec<String>,
    /// Maximum number of response bytes the agent will read. Hard cap
    /// so a misbehaving server cannot exhaust memory.
    pub max_bytes: usize,
    /// Per-request connect+read timeout, in milliseconds.
    pub timeout_ms: u64,
    /// `User-Agent` sent on every request. Defaults to a
    /// Chrome-on-Linux string: many origins answer `403` to
    /// non-browser clients, so the agent poses as a browser.
    pub user_agent: String,
}

impl Default for WebFetchConfig {
    fn default() -> Self {
        Self {
            allow_public: false,
            allowlist: Vec::new(),
            max_bytes: 2 * 1024 * 1024,
            timeout_ms: 30_000,
            user_agent: nagent_agents::agents::web_fetch::BROWSER_USER_AGENT.to_string(),
        }
    }
}

impl WebFetchConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlWebFetchConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// WeatherAPI.com credentials for the `get_weather` agent.
///
/// The free WeatherAPI.com tier covers 1M calls/month and returns
/// current conditions + 14-day forecast + 24h hourly + history +
/// astronomy (sunrise/sunset, moon phase) for any location. The
/// agent is hard-failed when `api_key` is empty: an unauthenticated
/// user gets a clear error pointing at the signup page rather than
/// a confusing 401 from the upstream.
#[derive(Debug, Clone)]
pub struct WeatherConfig {
    /// WeatherAPI.com API key. Register at
    /// <https://www.weatherapi.com/> for a free key.
    pub api_key: String,
    /// Per-request connect+read timeout, in milliseconds.
    pub timeout_ms: u64,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture. Defaults to the production
    /// WeatherAPI.com host.
    pub base_url: String,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            timeout_ms: 8_000,
            base_url: "https://api.weatherapi.com".to_string(),
        }
    }
}

impl WeatherConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlWeatherConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the `unit_convert` agent (pure local — no API key).
#[derive(Debug, Clone)]
pub struct UnitConvertConfig {
    /// Per-request timeout in milliseconds. Defaults to 5 s, which is
    /// generous for a local table lookup; the knob exists primarily so
    /// integration tests can drop it when calling the agent
    /// synchronously from the LLM proxy loop.
    pub timeout_ms: u64,
}

impl Default for UnitConvertConfig {
    fn default() -> Self {
        Self { timeout_ms: 5_000 }
    }
}

impl UnitConvertConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlUnitConvertConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            timeout_ms: resolve_primitive(
                env_opt("UNIT_CONVERT_TIMEOUT_MS").as_deref(),
                toml.timeout_ms,
                defaults.timeout_ms,
                "UNIT_CONVERT_TIMEOUT_MS",
            )?,
        })
    }
}

/// Knobs for the `wikipedia` agent.
///
/// Wikipedia's REST API is anonymous (no API key) and unlimited for
/// reasonable use, but Wikimedia's policy requires a `User-Agent`
/// header identifying the client. The agent sets one unconditionally;
/// `user_agent` is exposed here so operators can customise the
/// contact string (e.g. add their own contact URL).
#[derive(Debug, Clone)]
pub struct WikipediaConfig {
    /// Per-request timeout in milliseconds. Defaults to 5 s.
    pub timeout_ms: u64,
    /// Override the upstream base URL. Defaults to the canonical
    /// `https://en.wikipedia.org/api/rest_v1`. Useful for tests
    /// pointing at a loopback fixture.
    pub base_url: String,
    /// `User-Agent` sent on every request. Wikimedia rejects clients
    /// without a `User-Agent`, and de-prioritises generic ones — keep
    /// this descriptive and add a contact URL.
    pub user_agent: String,
}

impl Default for WikipediaConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            base_url: "https://en.wikipedia.org/api/rest_v1".to_string(),
            user_agent: format!("nagent-wikipedia-agent/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

impl WikipediaConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlWikipediaConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the `dictionary` agent.
///
/// The Free Dictionary API (<https://api.dictionaryapi.dev/>) is
/// anonymous (no API key required) and returns definitions,
/// phonetics, examples, and synonyms for English words. The agent
/// calls it over plain HTTPS; no `User-Agent` policy to honour, no
/// rate-limit beyond the published fair-use cap.
#[derive(Debug, Clone)]
pub struct DictionaryConfig {
    /// Per-request timeout in milliseconds. Defaults to 5 s.
    pub timeout_ms: u64,
    /// Override the upstream base URL. Defaults to the canonical
    /// `https://api.dictionaryapi.dev/api/v2`. Useful for tests
    /// pointing at a loopback fixture.
    pub base_url: String,
}

impl Default for DictionaryConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            base_url: "https://api.dictionaryapi.dev/api/v2".to_string(),
        }
    }
}

impl DictionaryConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlDictionaryConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the `get_stock_quote` agent (Twelve Data, consolidated
/// plan §3.2 P2-3). Mirrors [`nagent_agents::StockAgentConfig`]; the
/// API key is operator-level (env `STOCK_API_KEY` / TOML
/// `[agents.stock].api_key`), never a per-user vault credential.
#[derive(Debug, Clone)]
pub struct StockConfig {
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
    /// Twelve Data API key. Empty = the agent refuses to register at
    /// boot (warning logged, `get_stock_quote` absent from the
    /// registry).
    pub api_key: String,
    /// API base URL override (tests / self-hosted proxies).
    pub base_url: String,
    /// Client-side token-bucket budget (requests per minute).
    pub requests_per_minute: u32,
}

impl Default for StockConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 8_000,
            api_key: String::new(),
            base_url: "https://api.twelvedata.com".to_string(),
            requests_per_minute: 8,
        }
    }
}

impl StockConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlStockConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
            api_key: resolve_opt_string(
                env_opt("STOCK_API_KEY").as_deref(),
                toml.api_key.as_deref(),
            )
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
}

/// Knobs for the `read_document` agent (server-bound doc access via
/// the `DocumentSource` trait).
#[derive(Debug, Clone)]
pub struct ReadDocumentConfig {
    /// Per-request timeout in milliseconds for the underlying
    /// document fetch.
    pub timeout_ms: u64,
    /// Maximum characters the agent returns to the LLM per call.
    pub max_extracted_chars: usize,
    /// Hard cap on the number of pages one range-mode read may
    /// return. Mirrors the corresponding `[documents]` knob; the
    /// agent's `read_document` config carries it separately so a
    /// future per-agent override is possible without changing the
    /// documents schema.
    pub max_pages_per_call: u32,
    /// Hard cap on the total characters one range-mode read may
    /// return.
    pub max_page_chars_per_call: usize,
}

impl Default for ReadDocumentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            max_extracted_chars: 100_000,
            max_pages_per_call: 20,
            max_page_chars_per_call: 20_000,
        }
    }
}

impl ReadDocumentConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlReadDocumentConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the CalDAV plugin (plan 1790963194218).
///
/// v1 ships three LLM tools — `caldav_list_events`,
/// `caldav_get_event`, `caldav_create_event` — and a
/// setup-only `caldav_list_calendars` HTTP endpoint. The
/// `allowlist` is mandatory for any deployment that talks to
/// a public CalDAV server: when empty, the default-deny SSRF
/// policy of the egress layer rejects every public host.
#[derive(Debug, Clone)]
pub struct CalDavConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// Hostname allow-list (suffix match, case-insensitive).
    /// When non-empty, only the listed hosts (or their
    /// subdomains, for `*.foo` entries) may be reached.
    pub allowlist: Vec<String>,
    /// Hard cap on the number of events `caldav_list_events`
    /// returns per call.
    pub max_events: usize,
    /// Cap on the iCalendar body the client will accept
    /// (bytes). Caps memory per `caldav_get_event` /
    /// `caldav_create_event` round-trip.
    pub max_body_bytes: usize,
}

impl Default for CalDavConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 15_000,
            allowlist: Vec::new(),
            max_events: 250,
            max_body_bytes: 2 * 1024 * 1024,
        }
    }
}

impl CalDavConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlCalDavConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the X timeline agent (plan 1790695073418). Mirrors
/// the shape of the agents crate's `XTimelineAgentConfig`; the
/// `From` impl in `crate::agents` converts one to the other.
#[derive(Debug, Clone)]
pub struct XTimelineConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// LLM-callable upper bound on the number of posts returned
    /// per call.
    pub max_posts: usize,
    /// Hostname allow-list applied to the timeline URL. Default
    /// `["api.x.com", "x.com"]`.
    pub allowlist: Vec<String>,
    /// In-process cache TTL (per `(user_id, mode)` pair). `0`
    /// disables the cache entirely.
    pub cache_ttl_secs: u64,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture. Defaults to
    /// `https://api.x.com`.
    pub base_url: String,
}

impl Default for XTimelineConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 8_000,
            max_posts: 20,
            allowlist: vec!["api.x.com".to_string(), "x.com".to_string()],
            cache_ttl_secs: 60,
            base_url: "https://api.x.com".to_string(),
        }
    }
}

impl XTimelineConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlXTimelineConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the IMAP/SMTP email agent family (plan 1791566269874).
///
/// Two `ServiceDef`s — `email_imap` and `email_smtp` — collect the
/// per-user credentials (host, port, tls_mode, username, password,
/// and an SMTP-only `from_address`). This struct holds the
/// **operator** knobs: the hostname allow-list, the protocol
/// timeout, the body-size caps, the recipient allow-list, and the
/// per-deployment TLS posture. The wire client is built per call
/// from this config + the per-user vault at request time.
///
/// `allowlist` is mandatory for any deployment that talks to a
/// public IMAP / SMTP server: when empty, the default-deny
/// posture refuses every call. `recipient_allowlist` defaults to
/// empty; the `email_send` agent then narrows the outbound
/// recipient set to the user's own `from_address` only.
#[derive(Debug, Clone)]
pub struct EmailConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// Hostname allow-list applied to **IMAP** servers
    /// (suffix match, case-insensitive). When non-empty, only
    /// the listed hosts (or their subdomains, for `*.foo`
    /// entries) may be reached. When empty, every IMAP call
    /// is refused.
    ///
    /// The IMAP allow-list governs *reads* — what the user is
    /// allowed to fetch / search through the LLM. Operators
    /// who want a permissive read posture (any public IMAP
    /// server, e.g. for a personal-assistant use case) keep
    /// this broad; operators running a single corporate
    /// mailbox lock it to that host.
    pub imap_allowlist: Vec<String>,
    /// Hostname allow-list applied to **SMTP** servers
    /// (suffix match, case-insensitive). When non-empty, only
    /// the listed hosts (or their subdomains, for `*.foo`
    /// entries) may be reached. When empty, every SMTP call
    /// is refused.
    ///
    /// The SMTP allow-list is intentionally separate from the
    /// IMAP one because write operations have a higher blast
    /// radius than read operations. A common posture is:
    ///   * `imap_allowlist = ["*"]` (or a broad set) so the
    ///     user can read from any mailbox they connect to.
    ///   * `smtp_allowlist = ["smtp.corporate.example"]` (a
    ///     single trusted relay) so the user can only send
    ///     through the corporate gateway, never through an
    ///     arbitrary open relay.
    ///     The reverse posture (locked read, open write) is
    ///     nonsense and the server still respects the per-list
    ///     decision.
    pub smtp_allowlist: Vec<String>,
    /// Hard cap on the number of summaries
    /// `email_list_inbox` / `email_search` return per call.
    pub max_messages_per_call: usize,
    /// Cap on the size of a single RFC 5322 body the LLM ever
    /// sees (bytes).
    pub max_body_bytes: usize,
    /// Cap on the size of one attachment metadata envelope.
    /// The body of the attachment is never decoded in v1
    /// (`max_attachment_bytes = 0` in the default).
    pub max_attachment_bytes: usize,
    /// Operator-set outbound `to` / `cc` / `bcc` allow-list
    /// for `email_send`. Empty = the user's own
    /// `from_address` only.
    pub recipient_allowlist: Vec<String>,
    /// Default `EHLO` identity used by the SMTP probe.
    pub default_probe_helo: String,
    /// When `true`, the agent accepts `tls_mode = "none"` for
    /// IMAP. Off by default (RFC 3501 §3.4 — clear-text IMAP
    /// violates the MUST-NOT-USE-PLAINTEXT rule).
    pub allow_cleartext_imap: bool,
    /// When `true`, the agent accepts `tls_mode = "none"` for
    /// SMTP. Off by default; only enabled for relay scenarios
    /// the operator controls.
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
            timeout_ms: 15_000,
            imap_allowlist: Vec::new(),
            smtp_allowlist: Vec::new(),
            max_messages_per_call: 100,
            max_body_bytes: 2 * 1024 * 1024,
            // v1 refuses all attachment decodes; the envelope
            // surfaces metadata only.
            max_attachment_bytes: 0,
            recipient_allowlist: Vec::new(),
            default_probe_helo: "nagent.local".to_string(),
            allow_cleartext_imap: false,
            allow_cleartext_smtp: false,
            strict_tls: true,
        }
    }
}

impl EmailConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlEmailConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the twenty read-only `github_*` agents (plan
/// 1795597719368 + the nine project-analysis tools of plan
/// 1795894436141 §1). Mirrors the shape of the agents crate's
/// `GithubAgentConfig`; the `From` impl in `crate::agents`
/// converts one to the other.
///
/// The per-user personal access token is NOT part of this
/// config — it lives in the per-user vault under the `github`
/// service id. This struct holds the operator knobs only.
#[derive(Debug, Clone)]
pub struct GithubConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// Hard cap on the `limit` argument of every list tool.
    pub max_items: usize,
    /// Cap on issue / PR / file bodies the LLM ever sees (bytes).
    pub max_body_bytes: usize,
    /// In-process response cache TTL keyed by
    /// `(user_id, tool, args)`. `0` disables the cache.
    pub cache_ttl_secs: u64,
    /// Persistent L2 cache TTL (the `github_cache` table behind
    /// `nagent_github::GithubCacheStore`), keyed by
    /// `(user_id, account, tool, args_hash)`. Survives restarts;
    /// entries with an etag are revalidated with `If-None-Match`
    /// (a 304 refreshes the entry without consuming quota).
    /// Default 3 600 s (1 h); `0` disables L2.
    pub cache_persist_ttl_secs: u64,
    /// Hostname allow-list applied to every GitHub API URL.
    /// Default `["api.github.com"]`. GitHub Enterprise Server
    /// deployments override `base_url` AND this list.
    pub allowlist: Vec<String>,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture and for GHES. Defaults
    /// to `https://api.github.com`.
    pub base_url: String,
    /// Cap on the named accounts in the per-user `github.accounts`
    /// vault field (plan 1795793328177). Default 8.
    pub max_accounts: usize,
    /// Bound on the concurrent `account: "all"` fan-out. Default 4.
    pub aggregate_concurrency: usize,
    /// Cap on a single file's `patch` in the PR-files /
    /// commit-detail tools (bytes). Default 8 KiB.
    pub max_patch_bytes: usize,
    /// Cap on the whole PR diff text returned by
    /// `github_get_pr_diff` (bytes). Default 256 KiB.
    pub max_diff_bytes: usize,
    /// Cap on the entries returned by `github_get_repo_tree`.
    /// Default 2 000.
    pub max_tree_entries: usize,
    /// Max pages fetched by the paginated tools
    /// (`github_get_pr_files`). Default 3.
    pub max_files_pages: usize,
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 10_000,
            max_items: 100,
            max_body_bytes: 65_536,
            cache_ttl_secs: 60,
            cache_persist_ttl_secs: 3_600,
            allowlist: vec!["api.github.com".to_string()],
            base_url: "https://api.github.com".to_string(),
            max_accounts: 8,
            aggregate_concurrency: 4,
            max_patch_bytes: 8 * 1024,
            max_diff_bytes: 256 * 1024,
            max_tree_entries: 2_000,
            max_files_pages: 3,
        }
    }
}

impl GithubConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlGithubConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

/// Knobs for the `local_fs` agent family (plan 1795894436141
/// residual §2): the read-only `local_list_files` /
/// `local_read_file` tools plus, behind the `local-write-agent`
/// cargo feature, the sandboxed `local_write_file` /
/// `local_edit_file` write tools — all confined to
/// `allowed_roots`.
///
/// The sandbox is fail-closed: an empty `allowed_roots` disables
/// the feature (the descriptor table refuses to register the
/// agents), and every path is canonicalised and confined to a
/// canonical root before any access.
#[derive(Debug, Clone)]
pub struct LocalFsConfig {
    /// Absolute paths the local-fs tools may access under. Empty =
    /// feature disabled. TOML `[agents.local_fs].allowed_roots`,
    /// env `LOCAL_FS_ALLOWED_ROOTS` (comma-separated).
    pub allowed_roots: Vec<std::path::PathBuf>,
    /// Hard cap on a single file's returned content (bytes).
    /// Env `LOCAL_FS_MAX_FILE_BYTES`. Default 256 KiB.
    pub max_file_bytes: usize,
    /// Hard cap on the total content bytes one call may return.
    /// Env `LOCAL_FS_MAX_TOTAL_BYTES`. Default 2 MiB.
    pub max_total_bytes: usize,
    /// Hard cap on the entries one `local_list_files` call returns.
    /// Env `LOCAL_FS_MAX_FILES`. Default 500.
    pub max_files: usize,
    /// Follow symlinks whose target stays inside the root. When
    /// `false` (default) any symlinked path component is refused.
    /// Env `LOCAL_FS_FOLLOW_SYMLINKS`.
    pub follow_symlinks: bool,
    /// Hard cap on the content bytes one `local_write_file` call
    /// may write, and on the size of a file `local_edit_file` may
    /// read + rewrite. Env `LOCAL_FS_MAX_WRITE_BYTES`.
    /// Default 256 KiB.
    pub max_write_bytes: usize,
    /// Extra directory names/globs the recursive walkers always
    /// skip, on top of the auto-detected project build dirs. TOML
    /// `[agents.local_fs].skip_dirs`, env `LOCAL_FS_SKIP_DIRS`
    /// (comma-separated). Default empty.
    pub skip_dirs: Vec<String>,
    /// Auto-detect project build dirs while walking (`Cargo.toml` →
    /// `target`, `package.json` → `node_modules`, slash-less
    /// `.gitignore` patterns). TOML
    /// `[agents.local_fs].detect_project_dirs`, env
    /// `LOCAL_FS_DETECT_PROJECT_DIRS`. Default `true`.
    pub detect_project_dirs: bool,
}

impl Default for LocalFsConfig {
    fn default() -> Self {
        Self {
            allowed_roots: Vec::new(),
            max_file_bytes: 256 * 1024,
            max_total_bytes: 2 * 1024 * 1024,
            max_files: 500,
            follow_symlinks: false,
            max_write_bytes: 256 * 1024,
            skip_dirs: Vec::new(),
            detect_project_dirs: true,
        }
    }
}

impl LocalFsConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlLocalFsConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        let roots_csv = resolve_csv(
            env_opt("LOCAL_FS_ALLOWED_ROOTS").as_deref(),
            toml.allowed_roots,
            Vec::new(),
        );
        Ok(Self {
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
}

/// Knobs for the `local_exec` agent (plan 1796022909851 gap G1) —
/// run one allowlisted command (no shell) inside the
/// `[agents.local_fs].allowed_roots` sandbox.
///
/// The sandbox roots are shared with local-fs; the exec-specific
/// knobs live here. The agent is only registered when the
/// `local-exec-agent` cargo feature is on (part of `all-agents`) AND
/// `local_fs.allowed_roots` is non-empty (or `[sandboxes]` enabled).
#[derive(Debug, Clone)]
pub struct LocalExecConfig {
    /// Bare program names the tool may exec. TOML
    /// `[agents.local_exec].allowed_commands`, env
    /// `LOCAL_EXEC_ALLOWED_COMMANDS` (comma-separated).
    /// Default [`DEV_LOOP_ALLOWED_COMMANDS`].
    pub allowed_commands: Vec<String>,
    /// Per-call timeout in milliseconds; the child is killed on
    /// expiry. Env `LOCAL_EXEC_TIMEOUT_MS`. Default 60 000; the
    /// dev-loop profile documents [`LONG_BUILD_TIMEOUT_MS`].
    pub timeout_ms: u64,
    /// Hard cap on captured stdout bytes AND on captured stderr
    /// bytes per call (each capped separately). Env
    /// `LOCAL_EXEC_MAX_OUTPUT_BYTES`. Default 64 KiB; the dev-loop
    /// profile documents [`LONG_BUILD_MAX_OUTPUT_BYTES`]. Over-cap
    /// streams are returned head+tail (see `output_tail_bytes`).
    pub max_output_bytes: usize,
    /// Bytes kept from the END of each over-cap stream. TOML
    /// `[agents.local_exec].output_tail_bytes`, env
    /// `LOCAL_EXEC_OUTPUT_TAIL_BYTES`. Default 16 KiB.
    pub output_tail_bytes: usize,
    /// `git` write verbs granted outside a dev sandbox. TOML
    /// `[agents.local_exec].git_write_verbs`, env
    /// `LOCAL_EXEC_GIT_WRITE_VERBS` (comma-separated). Empty by
    /// default. Unknown verbs are dropped at boot so a typo cannot
    /// silently widen the policy.
    pub git_write_verbs: Vec<String>,
}

impl Default for LocalExecConfig {
    fn default() -> Self {
        Self {
            allowed_commands: DEV_LOOP_ALLOWED_COMMANDS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            timeout_ms: 60_000,
            max_output_bytes: 64 * 1024,
            output_tail_bytes: 16 * 1024,
            git_write_verbs: Vec::new(),
        }
    }
}

impl LocalExecConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlLocalExecConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        let mut git_write_verbs = resolve_csv(
            env_opt("LOCAL_EXEC_GIT_WRITE_VERBS").as_deref(),
            toml.git_write_verbs,
            defaults.git_write_verbs,
        );
        git_write_verbs.retain(|v| ALLOWABLE_GIT_WRITE_VERBS.contains(&v.as_str()));
        Ok(Self {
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
}

/// Runtime knobs for the `mcp_*` agents (plan 1796030114001). The
/// agents-crate twin is [`nagent_agents::McpAgentConfig`]; this
/// struct owns the TOML / env parsing, including reading the
/// per-server bearer token from its `token_env` env var (the
/// token itself never lands in the TOML mirror).
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// Operator-configured MCP servers, registered at boot.
    pub servers: Vec<nagent_agents::McpServerConfig>,
    /// Global hostname allowlist for every MCP connection. Empty =
    /// per-user servers refused (fail-closed).
    pub allowlist: Vec<String>,
    /// Allow public-IP endpoints when the host is not allowlisted.
    pub allow_public: bool,
    pub connect_timeout_ms: u64,
    pub call_timeout_ms: u64,
    pub schema_cache_secs: u64,
    pub max_output_bytes: usize,
    pub max_schema_bytes: usize,
    pub max_servers_per_user: usize,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            allowlist: Vec::new(),
            allow_public: false,
            connect_timeout_ms: 10_000,
            call_timeout_ms: 60_000,
            schema_cache_secs: 300,
            max_output_bytes: 64 * 1024,
            max_schema_bytes: 256 * 1024,
            max_servers_per_user: 16,
        }
    }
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

impl McpConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlMcpConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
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
        let servers_env: Option<Vec<nagent_agents::McpServerConfig>> = match env_opt("MCP_SERVERS")
        {
            Some(raw) => {
                let parsed: Vec<crate::config::file::TomlMcpServer> = serde_json::from_str(&raw)
                    .map_err(|e| {
                        ConfigError::Invalid(format!("MCP_SERVERS is not valid JSON: {e}"))
                    })?;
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

        Ok(Self {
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
        let cfg = GithubConfig::default();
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
        let cfg = GithubConfig::from_env_with_toml(Some(&toml)).expect("parses");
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

/// Knobs for the ten read-only `shortcut_*` agents (plan
/// 1795597719369). Mirrors the shape of the agents crate's
/// `ShortcutAgentConfig`; the `From` impl in `crate::agents`
/// converts one to the other.
///
/// The per-user API token is NOT part of this config — it lives
/// in the per-user vault under the `shortcut` service id. This
/// struct holds the operator knobs only.
#[derive(Debug, Clone)]
pub struct ShortcutConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// Hard cap on the `limit` argument of every list tool.
    pub max_items: usize,
    /// Cap on story/epic descriptions and comment bodies the LLM
    /// ever sees (bytes).
    pub max_body_bytes: usize,
    /// In-process response cache TTL keyed by
    /// `(user_id, tool, args)`. `0` disables the cache.
    pub cache_ttl_secs: u64,
    /// Hostname allow-list applied to every Shortcut API URL.
    /// Default `["api.app.shortcut.com"]`.
    pub allowlist: Vec<String>,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture. Defaults to
    /// `https://api.app.shortcut.com/api/v3`.
    pub base_url: String,
    /// Default Shortcut search query used by `shortcut_list_backlog`.
    pub backlog_query: String,
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 10_000,
            max_items: 200,
            max_body_bytes: 65_536,
            cache_ttl_secs: 60,
            allowlist: vec!["api.app.shortcut.com".to_string()],
            base_url: "https://api.app.shortcut.com/api/v3".to_string(),
            backlog_query: "is:story is:backlog !is:archived".to_string(),
        }
    }
}

impl ShortcutConfig {
    pub fn from_env_with_toml(
        toml: Option<&crate::config::file::TomlShortcutConfig>,
    ) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        Ok(Self {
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
}

#[cfg(test)]
mod shortcut_config_tests {
    use super::*;

    #[test]
    fn shortcut_defaults_match_docs() {
        // The defaults documented in docs/integrations/shortcut.md
        // and README.md's env matrix.
        let cfg = ShortcutConfig::default();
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
        let cfg = ShortcutConfig::from_env_with_toml(Some(&toml)).expect("parses");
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
        let cfg = LocalFsConfig::default();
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
        let cfg = LocalFsConfig::from_env_with_toml(Some(&toml)).expect("parses");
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
        let cfg = LocalExecConfig::default();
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
        let cfg = LocalExecConfig::from_env_with_toml(Some(&toml)).expect("parses");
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
        let cfg = LocalExecConfig::from_env_with_toml(Some(&toml)).expect("parses");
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
