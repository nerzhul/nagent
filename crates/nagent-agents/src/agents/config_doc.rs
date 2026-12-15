//! Plain per-agent `*Config` structs.
//!
//! Each config struct is "plain" — only a `Default` impl and the
//! fields the agent reads. TOML / env parsing lives in
//! `nagent-server::config` because the toml-mirror structs
//! (`TomlWebFetchConfig`, …) are part of the server's
//! `ConfigFile`/`Config` surface, not of this crate.
//!
//! A new agent writes its config here (one struct, one Default impl);
//! the server's `config::agents.rs` adds the matching TOML mirror +
//! `from_env_with_toml` parser.

// Re-exported at crate root.
#![allow(dead_code)]

use crate::agents::web_fetch::BROWSER_USER_AGENT;

/// Knobs for the `web_fetch` agent.
#[derive(Debug, Clone)]
pub struct WebFetchAgentConfig {
    /// When `true`, the agent is allowed to connect to public IP
    /// ranges. Loopback and private (RFC1918 / ULA) addresses are
    /// still blocked as SSRF protection. Default: `false`.
    pub allow_public: bool,
    /// Hostname allow-list (suffix match, case-insensitive). When
    /// non-empty, takes precedence over `allow_public` and only the
    /// listed hosts (or their subdomains, for `*.foo` entries) may
    /// be fetched. Default: empty.
    pub allowlist: Vec<String>,
    /// Maximum number of response bytes the agent will read. Hard cap
    /// so a misbehaving server cannot exhaust memory.
    pub max_bytes: usize,
    /// Per-request connect+read timeout, in milliseconds.
    pub timeout_ms: u64,
    /// `User-Agent` sent on every request. Defaults to a
    /// Chrome-on-Linux string (see
    /// [`crate::agents::web_fetch::BROWSER_USER_AGENT`]) because a lot
    /// of origins answer `403` to non-browser clients.
    pub user_agent: String,
}

impl Default for WebFetchAgentConfig {
    fn default() -> Self {
        Self {
            allow_public: false,
            allowlist: Vec::new(),
            max_bytes: 2 * 1024 * 1024,
            timeout_ms: 30_000,
            user_agent: BROWSER_USER_AGENT.to_string(),
        }
    }
}

/// Knobs for the `get_weather` agent (WeatherAPI.com).
#[derive(Debug, Clone)]
pub struct WeatherAgentConfig {
    /// WeatherAPI.com API key. The agent refuses to run when empty.
    pub api_key: String,
    /// Per-request connect+read timeout, in milliseconds.
    pub timeout_ms: u64,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture. Defaults to the production
    /// WeatherAPI.com host.
    pub base_url: String,
}

impl Default for WeatherAgentConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            timeout_ms: 8_000,
            base_url: "https://api.weatherapi.com".to_string(),
        }
    }
}

/// Knobs for the `unit_convert` agent (pure local — no API key).
#[derive(Debug, Clone)]
pub struct UnitConvertAgentConfig {
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
}

impl Default for UnitConvertAgentConfig {
    fn default() -> Self {
        Self { timeout_ms: 5_000 }
    }
}

/// Knobs for the `wikipedia` agent.
#[derive(Debug, Clone)]
pub struct WikipediaAgentConfig {
    /// Per-request timeout in milliseconds. Defaults to 5 s.
    pub timeout_ms: u64,
    /// Override the upstream base URL.
    pub base_url: String,
    /// `User-Agent` sent on every request. Wikimedia rejects
    /// clients without a descriptive `User-Agent`.
    pub user_agent: String,
}

impl Default for WikipediaAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            base_url: "https://en.wikipedia.org/api/rest_v1".to_string(),
            user_agent: format!("nagent-wikipedia-agent/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// Knobs for the `dictionary` agent (anonymous Free Dictionary API).
#[derive(Debug, Clone)]
pub struct DictionaryAgentConfig {
    /// Per-request timeout in milliseconds. Defaults to 5 s.
    pub timeout_ms: u64,
    /// Override the upstream base URL.
    pub base_url: String,
}

impl Default for DictionaryAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            base_url: "https://api.dictionaryapi.dev/api/v2".to_string(),
        }
    }
}

/// Knobs for the `get_stock_quote` agent (Twelve Data `/quote`,
/// consolidated plan §3.2 P2-3).
///
/// The API key is an operator-level secret (env `STOCK_API_KEY` or
/// TOML `[agents.stock].api_key`) — never a per-user vault credential.
/// Without a key the descriptor's build closure returns `Err` and
/// `AgentRegistry::from_config` logs the skip, so `get_stock_quote`
/// stays unregistered instead of failing every invoke.
#[derive(Debug, Clone)]
pub struct StockAgentConfig {
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
    /// Twelve Data API key. Empty = the agent refuses to register.
    pub api_key: String,
    /// API base URL — overridable for tests (loopback stub) and
    /// self-hosted proxies. Trailing slashes are tolerated.
    pub base_url: String,
    /// Client-side token-bucket budget: requests per minute. The
    /// free Twelve Data tier is 8 req/min (800/day); exceeding the
    /// local budget surfaces `AgentError::RateLimited` with a
    /// Retry-After hint instead of burning upstream quota.
    pub requests_per_minute: u32,
}

impl Default for StockAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 8_000,
            api_key: String::new(),
            base_url: "https://api.twelvedata.com".to_string(),
            requests_per_minute: 8,
        }
    }
}

/// Knobs for the `calculate` agent (pure local — `meval`).
#[derive(Debug, Clone)]
pub struct CalculateAgentConfig {
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
}

impl Default for CalculateAgentConfig {
    fn default() -> Self {
        Self { timeout_ms: 3_000 }
    }
}

/// Knobs for the `get_datetime` agent (pure local — `chrono-tz`).
#[derive(Debug, Clone)]
pub struct DateTimeAgentConfig {
    /// Per-request timeout in milliseconds.
    pub timeout_ms: u64,
}

impl Default for DateTimeAgentConfig {
    fn default() -> Self {
        Self { timeout_ms: 3_000 }
    }
}

/// Knobs for the `read_document` agent.
#[derive(Debug, Clone)]
pub struct ReadDocumentAgentConfig {
    /// Per-request timeout in milliseconds for the underlying
    /// document fetch.
    pub timeout_ms: u64,
    /// Maximum characters the agent returns to the LLM per call.
    pub max_extracted_chars: usize,
    /// Hard cap on the number of pages one range-mode read may
    /// return. Surfaces through `DocumentSource::max_pages_per_call`
    /// so the agent can validate user-supplied `page_range`
    /// arguments before opening a single page file.
    pub max_pages_per_call: u32,
    /// Hard cap on the total characters one range-mode read may
    /// return. Surfaces through
    /// `DocumentSource::max_page_chars_per_call`.
    pub max_page_chars_per_call: usize,
}

impl Default for ReadDocumentAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 5_000,
            max_extracted_chars: 100_000,
            // Default 20 pages / 20 000 chars per range-mode read —
            // a single PDF page rarely exceeds 2 000 chars and
            // Ollama's default `num_ctx` of 2 048 tokens cannot
            // absorb more than a handful of pages in a single tool
            // result. Operators on a larger context window can
            // raise both knobs.
            max_pages_per_call: 20,
            max_page_chars_per_call: 20_000,
        }
    }
}

/// Knobs for the `local_fs` agent family (plan 1795894436141
/// residual §2): `local_list_files` / `local_read_file` (read-only)
/// plus, behind the `local-write-agent` feature,
/// `local_write_file` / `local_edit_file` (sandboxed writes).
///
/// The sandbox is fail-closed: `allowed_roots` empty means the
/// feature is disabled (the descriptor table refuses to register
/// the agents), and every path is canonicalised and checked
/// against the canonical roots before any access, so neither `..`
/// traversal nor symlink escapes can leave the sandbox.
#[derive(Debug, Clone)]
pub struct LocalFsAgentConfig {
    /// Absolute paths the tools may access under. Canonicalised at
    /// agent construction; a root that does not exist is dropped
    /// with a warning. Empty = feature disabled.
    pub allowed_roots: Vec<std::path::PathBuf>,
    /// Hard cap on a single file's returned content (bytes).
    /// Default 256 KiB.
    pub max_file_bytes: usize,
    /// Hard cap on the total content bytes one call may return.
    /// Default 2 MiB.
    pub max_total_bytes: usize,
    /// Hard cap on the number of entries one `local_list_files`
    /// call returns. Default 500.
    pub max_files: usize,
    /// When `false` (default), any symlinked path component is
    /// refused, even when the link target stays inside the root.
    /// When `true`, symlinks are followed but the canonicalised
    /// target must still be inside the canonical root (escape is
    /// refused either way).
    pub follow_symlinks: bool,
    /// Hard cap on the content bytes one `local_write_file` call
    /// may write, and on the size of a file `local_edit_file` may
    /// read + rewrite. Default 256 KiB.
    pub max_write_bytes: usize,
    /// Extra directory names/globs the recursive walkers
    /// (`local_list_files` / `local_find` / `local_grep`) always
    /// skip, in addition to the auto-detected ones. Matched against
    /// the bare directory name (`*`/`?`/`[...]` supported).
    /// Default empty.
    pub skip_dirs: Vec<String>,
    /// When `true` (default), the walkers detect project roots by
    /// their marker files (`Cargo.toml` → skip `target`,
    /// `package.json` → skip `node_modules`, Python markers →
    /// skip `__pycache__` / `.venv` / …) and honour slash-less
    /// `.gitignore` directory patterns of every visited directory.
    /// The skip only applies to directory walking — an explicit
    /// `path` passed to `local_read_file` is still readable.
    pub detect_project_dirs: bool,
}

impl Default for LocalFsAgentConfig {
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

/// Knobs for the `local_exec` agent (plan 1796022909851 gap G1):
/// `local_exec` runs ONE allowlisted command (argv array, no shell)
/// with its working directory inside the
/// `[agents.local_fs].allowed_roots` sandbox.
///
/// The tool is fail-closed: it is only registered when the
/// `local-exec-agent` cargo feature is on (part of `all-agents`) AND
/// `allowed_roots` is non-empty (or `[sandboxes]` is enabled).
#[derive(Debug, Clone)]
pub struct LocalExecAgentConfig {
    /// Bare program names the tool may exec. No paths, no shell —
    /// argv is executed directly. `git` is additionally restricted
    /// to read-only verbs plus any [`Self::git_write_verbs`].
    /// Defaults to [`DEV_LOOP_ALLOWED_COMMANDS`]: the project
    /// toolchains a dev loop needs, not just the Rust ones.
    pub allowed_commands: Vec<String>,
    /// Per-call timeout in milliseconds; the child process is
    /// killed when it expires. Default 60 000 (60 s), which a full
    /// `cargo test --workspace` overruns — [`LONG_BUILD_TIMEOUT_MS`]
    /// is the value the dev-loop profile documents.
    pub timeout_ms: u64,
    /// Hard cap on the captured stdout bytes AND on the captured
    /// stderr bytes returned per call (each capped separately, read
    /// with a hard byte limit). Default 64 KiB. When a stream
    /// exceeds the cap, the returned text keeps the first
    /// `max_output_bytes - output_tail_bytes` bytes and the last
    /// `output_tail_bytes` bytes with a `…[N bytes truncated]…`
    /// marker between them, so build errors at the END of a log are
    /// not lost.
    pub max_output_bytes: usize,
    /// How many bytes of the END of each over-cap stream are kept
    /// alongside the head (see `max_output_bytes`). Default 16 KiB.
    pub output_tail_bytes: usize,
    /// `git` write verbs allowed **outside** a dev sandbox, on top
    /// of the always-allowed read-only verbs. Empty by default:
    /// widening this is the explicit per-operator grant the dev
    /// loop needs to branch/commit, and it is the only lever that
    /// makes a write verb reachable on the bare `allowed_roots`
    /// path. `push` / `fetch` / `pull` are refused regardless
    /// (AGENTS.md §7 — the human pushes).
    pub git_write_verbs: Vec<String>,
}

/// Dev-loop command profile for the non-sandbox `local_exec` path:
/// the Rust, Go, JS/TS and Python toolchains a user project
/// actually needs. Bare names only — argv is executed directly, no
/// shell. Cloning the sandbox profile keeps the two paths from
/// drifting apart.
pub const DEV_LOOP_ALLOWED_COMMANDS: &[&str] = &[
    "cargo",
    "rustc",
    "rustfmt",
    "go",
    "gofmt",
    "gopls",
    "golangci-lint",
    "staticcheck",
    "golint",
    "make",
    "cmake",
    "git",
    "rg",
    "grep",
    "tail",
    "head",
    "find",
    "ls",
    "cat",
    "wc",
    "diff",
    "deno",
    "node",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "bun",
    "python3",
    "pip3",
];

/// Timeout the dev-loop profile documents for a full workspace test
/// run (10 minutes), as opposed to the 60 s default.
pub const LONG_BUILD_TIMEOUT_MS: u64 = 600_000;

/// Output cap the dev-loop profile documents for a noisy build
/// (256 KiB per stream), as opposed to the 64 KiB default.
pub const LONG_BUILD_MAX_OUTPUT_BYTES: usize = 262_144;

/// `git` verbs a dev-loop operator grant may name. Deliberately
/// excludes every remote-touching verb: no credential story exists
/// for remotes that does not put a token in argv or the server env,
/// and AGENTS.md §7 keeps pushing a human action.
pub const ALLOWABLE_GIT_WRITE_VERBS: &[&str] = &[
    "init", "add", "commit", "branch", "checkout", "switch", "restore", "mv", "rm", "merge",
    "rebase", "reset", "tag", "stash",
];

impl Default for LocalExecAgentConfig {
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

/// Exec policy applied when a per-user dev sandbox is active (plan
/// 1796759253278). Filled by the server from `[sandboxes]`:
/// `allowed_commands` is the dev-large profile and `git_write_verbs`
/// the extra git write verbs; `sandbox_enabled` lets the descriptor
/// table register the `local_*` agents even when
/// `[agents.local_fs].allowed_roots` is empty (the tools then only
/// work inside an active sandbox).
#[derive(Debug, Clone, Default)]
pub struct SandboxAgentConfig {
    /// Whether the `[sandboxes]` subsystem is enabled at all.
    pub sandbox_enabled: bool,
    /// Bare program names `local_exec` may run inside an active
    /// sandbox. Empty + `sandbox_enabled` = no exec in sandboxes.
    pub allowed_commands: Vec<String>,
    /// Extra `git` write verbs allowed inside an active sandbox (on
    /// top of the hardcoded read-only verbs).
    pub git_write_verbs: Vec<String>,
}

/// Knobs for the CalDAV agent family (plan 1790963194218).
///
/// v1 ships three agents — `caldav_list_events`,
/// `caldav_get_event`, `caldav_create_event` — and a setup-only
/// `caldav_list_calendars` HTTP endpoint. Edit / delete are
/// explicitly out of scope; the per-user credentials live in the
/// existing AES-GCM vault under the `caldav` service id
/// (`url`, `username`, `password`).
#[derive(Debug, Clone)]
pub struct CalDavAgentConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// Hostname allow-list applied by the egress client to the
    /// CalDAV server URL and every per-user `url` value read from
    /// the vault. When non-empty, only the listed hosts (or
    /// their subdomains, for `*.foo` entries) may be reached.
    /// When empty, only loopback / private IPs pass the SSRF
    /// guard; public CalDAV servers (the common case) are
    /// rejected.
    pub allowlist: Vec<String>,
    /// Hard cap on the number of `VEVENT`s the `list_events`
    /// agent returns per call. CalDAV's `REPORT calendar-query`
    /// can return a large slice of the calendar; this caps the
    /// payload the LLM tool loop has to digest in one round.
    pub max_events: usize,
    /// Cap on the size of an iCalendar body the client will
    /// accept (bytes). Caps memory per `get_event` and
    /// `create_event` (PUT response).
    pub max_body_bytes: usize,
}

impl Default for CalDavAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 15_000,
            allowlist: Vec::new(),
            max_events: 250,
            max_body_bytes: 2 * 1024 * 1024,
        }
    }
}

/// Knobs for the `x_timeline` agent
///
/// v1 ships a single read-only agent that reads the calling user's
/// authenticated X home timeline (mode "Abonnements" by default,
/// "Pour Vous" on demand). The agent refreshes the access token
/// itself when X returns 401 (locked decision from the plan) and
/// caches the latest response per `(user_id, mode)` for
/// `cache_ttl_secs` so the user can ask "résume ma timeline X"
/// twice in a row without two upstream calls.
#[derive(Debug, Clone)]
pub struct XTimelineAgentConfig {
    /// Per-request connect+read timeout in milliseconds.
    pub timeout_ms: u64,
    /// LLM-callable upper bound on the number of posts returned
    /// per call (also enforced server-side before the response is
    /// shaped).
    pub max_posts: usize,
    /// Hostname allow-list applied by the egress client to the
    /// timeline URL. When non-empty, only the listed hosts (or
    /// their subdomains, for `*.foo` entries) may be reached. When
    /// empty, the default-deny SSRF policy rejects every public
    /// host.
    pub allowlist: Vec<String>,
    /// In-process cache TTL (per `(user_id, mode)` pair). `0`
    /// disables the cache entirely.
    pub cache_ttl_secs: u64,
    /// Override the upstream base URL — useful for integration
    /// tests against a loopback fixture. Defaults to the
    /// production `https://api.x.com` host.
    pub base_url: String,
}

impl Default for XTimelineAgentConfig {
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

/// Knobs for the four memory agents
/// (`memory_store` / `memory_recall` / `memory_list` /
/// `memory_forget`, plan 1791267136806).
#[derive(Debug, Clone)]
pub struct MemoryAgentConfig {
    /// Maximum number of decrypted rows the `memory_recall` agent
    /// returns in one call. The repository already caps at
    /// `nagent_db::memories::RECALL_HARD_LIMIT = 64`; this knob
    /// trims it further so the LLM only sees a digestable slice.
    pub recalled_top_k: usize,
}

/// Knobs for the two skill agents (`load_skill` / `save_skill`,
/// plan 1796053196518 phase 2). The agents crate only needs the
/// master switch: the byte/count caps are enforced by the
/// server-side `SkillSource` adapter over the `skills` table, so a
/// smaller value here would only weaken the gate.
#[derive(Debug, Clone)]
pub struct SkillsAgentConfig {
    /// Master switch mirrored from `[skills].enabled` /
    /// `SKILLS_ENABLED`. When `false` the descriptor build closures
    /// refuse, so neither agent is registered (the per-round
    /// skills block is skipped too — the source is not wired).
    pub enabled: bool,
}

impl Default for SkillsAgentConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for MemoryAgentConfig {
    fn default() -> Self {
        // Default mirrors the plan §1.4 "K = 10 for the
        // auto-prompt". Both the auto-prompt injection and the
        // `memory_recall` agent use this knob; the two paths
        // share the same effect because the system block is
        // decrypted at most once per turn.
        Self { recalled_top_k: 10 }
    }
}

/// Knobs for the `search_tools` meta-agent (plan 1791317253718).
///
/// Today the only knob is the `top_k` fallback. The hard cap
/// (`<= 20`) and the lower bound (`>= 1`) live on the agent
/// itself so a runaway request never gets past the argument
/// gate regardless of what the operator sets here.
#[derive(Debug, Clone)]
pub struct ToolSearchAgentConfig {
    /// Default `top_k` the agent returns when the LLM does not
    /// pass one. Mirrors the proxy's pre-selection default
    /// (`build_tools_for_round`) so the two paths ship a
    /// consistent number of tools to the model.
    pub default_top_k: usize,
}

impl Default for ToolSearchAgentConfig {
    fn default() -> Self {
        Self { default_top_k: 5 }
    }
}

/// Knobs for the IMAP/SMTP email agent family (plan 1791566269874).
///
/// v1 ships five agents — `email_list_inbox`, `email_get_message`,
/// `email_search`, `email_send`, `email_mark_read` — and two
/// setup-only HTTP probe endpoints (`/api/integrations/email_imap/probe`
/// and `/api/integrations/email_smtp/probe`). The agent config
/// carries the protocol-level surface (timeout, size caps,
/// recipient allow-list) AND the per-protocol hostname
/// allow-lists (IMAP vs SMTP). The two lists are kept
/// independent so a permissive read posture cannot accidentally
/// expose a write path — see `EmailConfig::imap_allowlist` /
/// `EmailConfig::smtp_allowlist` for the operator-facing rationale.
#[derive(Debug, Clone)]
pub struct EmailAgentConfig {
    /// Per-request connect+read timeout in milliseconds. The
    /// IMAP and SMTP wire clients share this cap.
    pub timeout_ms: u64,
    /// Cap on the number of summaries the `email_list_inbox`
    /// and `email_search` agents return in one call. Mirrors
    /// the CalDAV `max_events` knob.
    pub max_messages_per_call: usize,
    /// Cap on the size of a single RFC 5322 body the LLM ever
    /// sees (bytes). Caps memory per `email_get_message`.
    pub max_body_bytes: usize,
    /// Cap on the size of one attachment metadata envelope.
    /// The body of the attachment is **not** decoded in v1
    /// (`max_attachment_bytes` is exposed for the v2 follow-up).
    pub max_attachment_bytes: usize,
    /// Operator-set outbound `to` / `cc` / `bcc` allow-list
    /// for `email_send`. When empty, the user's own
    /// `from_address` is the only legal recipient.
    pub recipient_allowlist: Vec<String>,
    /// Default `EHLO` identity the SMTP probe uses. Mirrors
    /// `[email].default_probe_helo` on the server side.
    pub default_probe_helo: String,
    /// Hostname allow-list applied to the IMAP wire path.
    /// Mirrors `[email].imap_allowlist` on the server side.
    /// The four IMAP-side agents (`email_list_inbox`,
    /// `email_get_message`, `email_search`,
    /// `email_mark_read`) check this list on every call.
    pub imap_allowlist: Vec<String>,
    /// Hostname allow-list applied to the SMTP wire path.
    /// Mirrors `[email].smtp_allowlist` on the server side.
    /// The `email_send` agent checks this list on every call.
    pub smtp_allowlist: Vec<String>,
}

impl Default for EmailAgentConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 15_000,
            max_messages_per_call: 100,
            max_body_bytes: 2 * 1024 * 1024,
            // Attachments are a v2 follow-up; cap at 0 in v1 so
            // the agent refuses any LLM-driven attachment ask.
            max_attachment_bytes: 0,
            recipient_allowlist: Vec::new(),
            default_probe_helo: "nagent.local".to_string(),
            imap_allowlist: Vec::new(),
            smtp_allowlist: Vec::new(),
        }
    }
}

/// Knobs for the twenty read-only `github_*` agents (plan
/// 1795597719368 + the nine project-analysis tools of plan
/// 1795894436141 §1).
///
/// The agent family shares one `[agents.github]` section: every
/// tool goes through the same `GithubClient`, so one timeout /
/// item cap / body cap / cache TTL / allow-list / base URL
/// governs the whole family. The per-user personal access token
/// lives in the vault under the `github` service id — it is not
/// part of this config.
///
/// The struct itself lives in the `nagent-github` crate (the
/// pure wire client shared with the server's dashboard endpoints
/// and the repo probe); this alias keeps every
/// `GithubAgentConfig` path in `nagent-agents` and
/// `nagent-server` — including struct-literal construction in the
/// server's `From<config::GithubConfig>` impl — working unchanged.
pub use nagent_github::GithubConfig as GithubAgentConfig;

/// Knobs for the ten read-only `shortcut_*` agents (plan
/// 1795597719369).
///
/// The agent family shares one `[agents.shortcut]` section: every
/// tool goes through the same `ShortcutClient`, so one timeout /
/// item cap / body cap / cache TTL / allow-list / base URL /
/// backlog query governs the whole family. The per-user API token
/// lives in the vault under the `shortcut` service id — it is not
/// part of this config.
///
/// The struct itself lives in the `nagent-shortcut` crate (the
/// pure wire client shared with the server's dashboard endpoints);
/// this alias keeps every `ShortcutAgentConfig` path in
/// `nagent-agents` and `nagent-server` — including struct-literal
/// construction in the server's `From<config::ShortcutConfig>`
/// impl — working unchanged.
pub use nagent_shortcut::ShortcutConfig as ShortcutAgentConfig;
