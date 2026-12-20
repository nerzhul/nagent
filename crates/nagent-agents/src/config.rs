//! Re-export of the plain per-agent `*Config` structs at the crate
//! root. The TOML / env parsing for each config lives in
//! `nagent-server`'s `config::agents.rs` because the toml-mirror
//! structs (`TomlWebFetchConfig`, …) are part of the server's
//! `ConfigFile`/`Config` surface, not of this crate.

pub use crate::agents::config_doc::{
    ALLOWABLE_GIT_WRITE_VERBS, CalDavAgentConfig, CalculateAgentConfig, DEV_LOOP_ALLOWED_COMMANDS,
    DateTimeAgentConfig, DictionaryAgentConfig, EmailAgentConfig, GithubAgentConfig,
    LONG_BUILD_MAX_OUTPUT_BYTES, LONG_BUILD_TIMEOUT_MS, LocalExecAgentConfig, LocalFsAgentConfig,
    MemoryAgentConfig, ReadDocumentAgentConfig, SandboxAgentConfig, ShortcutAgentConfig,
    SkillsAgentConfig, StockAgentConfig, ToolSearchAgentConfig, UnitConvertAgentConfig,
    WeatherAgentConfig, WebFetchAgentConfig, WikipediaAgentConfig, XTimelineAgentConfig,
};
// Plain data, always compiled (like every other per-agent config);
// the `mcp-agent` cargo feature only gates the client / agent code
// that consumes them.

/// How a per-user MCP server authenticates to its remote endpoint.
/// The bearer token itself lives in the credentials vault under
/// service `mcp_<name>`, field `access_token` — never in the
/// `mcp_servers` row. `Oauth` uses the same `access_token` field
/// (populated by the `/api/auth/mcp/{name}/callback` round-trip) plus
/// `refresh_token` / `oauth_token_endpoint` for silent refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAuthKind {
    None,
    Bearer,
    Oauth,
}

/// One operator-configured MCP server (`[agents.mcp].servers[]`).
/// The endpoint is fixed at boot; `token` is resolved from the
/// configured env var by the server-side TOML parser.
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    /// Slug used in the agent-name prefix `mcp_<name>_…`.
    /// `[a-z0-9][a-z0-9-_]{0,40}`.
    pub name: String,
    /// Streamable-HTTP endpoint URL.
    pub url: String,
    /// Bearer token for the endpoint (from `token_env`), if any.
    pub token: Option<secrecy::SecretString>,
    /// When non-empty, only these MCP tools are registered.
    pub tool_allowlist: Vec<String>,
    /// Extra hostnames this server may be reached at, unioned with
    /// the global `[agents.mcp].allowlist` for the SSRF check.
    pub host_allowlist: Vec<String>,
    pub enabled: bool,
}

/// One per-user MCP server row, as resolved through the
/// `McpServerSource` capability trait at invoke time.
#[derive(Debug, Clone)]
pub struct McpUserServer {
    pub name: String,
    pub url: String,
    pub auth: McpAuthKind,
    pub tool_allowlist: Vec<String>,
    pub enabled: bool,
}

/// Knobs for the `mcp_*` agent family.
#[derive(Debug, Clone)]
pub struct McpAgentConfig {
    /// Operator-level servers, registered at boot.
    pub servers: Vec<McpServerConfig>,
    /// Global hostname allowlist applied to every MCP connection
    /// (operator servers union it with their own `host_allowlist`;
    /// per-user servers rely on it alone). Empty = per-user servers
    /// are refused (fail-closed) and operator servers only reach
    /// their own `host_allowlist`.
    pub allowlist: Vec<String>,
    /// When `false` (default), MCP endpoints must not resolve to
    /// public IPs unless their host is allowlisted — same posture
    /// as the strict egress pool.
    pub allow_public: bool,
    /// Connect + initialize timeout per server, milliseconds.
    pub connect_timeout_ms: u64,
    /// Per `tools/call` timeout, milliseconds.
    pub call_timeout_ms: u64,
    /// TTL of the cached `tools/list` schema per endpoint, seconds.
    pub schema_cache_secs: u64,
    /// Cap on one `tools/call` result payload, bytes.
    pub max_output_bytes: usize,
    /// Cap on the whole `tools/list` payload, bytes (the remote
    /// descriptions are untrusted input).
    pub max_schema_bytes: usize,
    /// Max MCP servers one user may register (phase 2 guard).
    pub max_servers_per_user: usize,
}

impl Default for McpAgentConfig {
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

/// Operator policy for the `query_metrics` agent (HL13). Egress
/// policy ONLY: endpoint URLs and mTLS material are per-user vault
/// config (`metrics` service), never operator config — a URL or cert
/// field added here would invert the per-user design (decision
/// §7-13).
#[derive(Debug, Clone)]
pub struct MetricsAgentConfig {
    /// Operator-controlled hostname allowlist. Unioned with each
    /// endpoint's own `host_allowlist` at query time. Empty +
    /// `allow_public = false` = per-user endpoints are refused
    /// (fail-closed, same posture as `[agents.mcp]`).
    pub allowlist: Vec<String>,
    /// When `false` (default), metrics endpoints must not resolve
    /// to public IPs unless their host is allowlisted.
    pub allow_public: bool,
    /// Per-user cap on the `metrics.endpoints` blob length (the
    /// `max_accounts` analogue).
    pub max_endpoints: usize,
    /// Total request timeout per query, milliseconds.
    pub timeout_ms: u64,
    /// Cap on one query response body, bytes.
    pub max_response_bytes: usize,
}

impl Default for MetricsAgentConfig {
    fn default() -> Self {
        Self {
            allowlist: Vec::new(),
            allow_public: false,
            max_endpoints: 8,
            timeout_ms: 30_000,
            max_response_bytes: 512 * 1024,
        }
    }
}

/// Bag of every per-agent config. Plain data only — the server
/// wraps it with its `from_env_with_toml` parser.
#[derive(Debug, Clone, Default)]
pub struct AgentConfigs {
    pub web_fetch: WebFetchAgentConfig,
    pub weather: WeatherAgentConfig,
    pub unit_convert: UnitConvertAgentConfig,
    pub wikipedia: WikipediaAgentConfig,
    pub dictionary: DictionaryAgentConfig,
    pub stock: StockAgentConfig,
    pub calculate: CalculateAgentConfig,
    pub datetime: DateTimeAgentConfig,
    pub read_document: ReadDocumentAgentConfig,
    pub caldav: CalDavAgentConfig,
    pub x_timeline: XTimelineAgentConfig,
    pub memory: MemoryAgentConfig,
    pub skills: SkillsAgentConfig,
    pub email: EmailAgentConfig,
    pub tool_search: ToolSearchAgentConfig,
    pub github: GithubAgentConfig,
    pub shortcut: ShortcutAgentConfig,
    pub local_fs: LocalFsAgentConfig,
    pub local_exec: LocalExecAgentConfig,
    /// Dev-sandbox exec policy, filled from the
    /// top-level `[sandboxes]` section by the server.
    pub sandboxes: SandboxAgentConfig,
    /// MCP knobs. Parsed unconditionally; the
    /// `mcp-agent` cargo feature gates registration only.
    pub mcp: McpAgentConfig,
    /// Metrics egress-policy knobs (HL13). Parsed unconditionally;
    /// the `metrics-agent` cargo feature gates registration only.
    pub metrics: MetricsAgentConfig,
}
