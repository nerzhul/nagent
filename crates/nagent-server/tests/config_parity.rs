//! Env/TOML/default parity snapshot for the `[agents]` config layer.
//!
//! The server config layer is mid-refactor: the per-agent mirror
//! structs in `nagent-server`'s `config::agents` are being replaced
//! by direct parsers that fill the agents-crate `*AgentConfig`
//! structs. The accepted env/TOML names, defaults, types and ranges
//! are the documented contract (AGENTS.md §5) — this test pins the
//! fully-resolved `AgentConfig` under a matrix of scenarios so any
//! transcription mistake in a migrated parser fails here:
//!
//! 1. **defaults** — no env, no TOML.
//! 2. **toml_only** — full `[agents]` TOML fixture, no env.
//! 3. **env_only** — every knob's env var set to a distinctive
//!    value, no TOML.
//! 4. **precedence** — the env matrix + the TOML fixture together;
//!    env must win over TOML everywhere, so the resolved config
//!    equals scenario 3's byte-for-byte.
//!
//! The golden strings are `Debug` renderings of the resolved
//! `AgentConfig`; they are compared as opaque text, which pins every
//! field (including the clamped `MEMORY_TOP_K` and the filtered
//! `LOCAL_EXEC_GIT_WRITE_VERBS`) without duplicating the schema.
//!
//! This is the only test in this binary that touches the process
//! environment, and it runs its scenarios sequentially inside one
//! `#[test]` fn — no locking needed, and the env vars are removed
//! again before the test ends.

use nagent_server::config::AgentConfig;
use nagent_server::config_file::TomlConfig;

/// Full `[agents]` fixture — every sub-table, every key, values
/// distinct from both the defaults and the env scenario.
const FULL_TOML: &str = r"
[agents]
enabled = false

[agents.web_fetch]
allow_public = true
allowlist = ['toml-wf-a.example', 'toml-wf-b.example']
max_bytes = 111111
timeout_ms = 11111
user_agent = 'toml-web-fetch'

[agents.get_weather]
api_key = 'toml-weather-key'
timeout_ms = 12222
base_url = 'https://toml-weather.example'

[agents.unit_convert]
timeout_ms = 13333

[agents.wikipedia]
timeout_ms = 14444
base_url = 'https://toml-wiki.example'
user_agent = 'toml-wikipedia'

[agents.dictionary]
timeout_ms = 15555
base_url = 'https://toml-dict.example'

[agents.stock]
api_key = 'toml-stock-key'
timeout_ms = 16666
base_url = 'https://toml-stock.example'
requests_per_minute = 16

[agents.read_document]
timeout_ms = 17777
max_extracted_chars = 177777
max_pages_per_call = 17
max_page_chars_per_call = 17777

[agents.caldav]
timeout_ms = 18888
allowlist = ['toml-caldav.example']
max_events = 18
max_body_bytes = 188888

[agents.x_timeline]
timeout_ms = 19999
max_posts = 19
allowlist = ['toml-xt.example']
cache_ttl_secs = 19
base_url = 'https://toml-xt.example'

[agents.memory]
recalled_top_k = 20

[agents.email]
timeout_ms = 21111
imap_allowlist = ['toml-imap.example']
smtp_allowlist = ['toml-smtp.example']
max_messages_per_call = 21
max_body_bytes = 211111
max_attachment_bytes = 21111
recipient_allowlist = ['toml-r@example.org']
default_probe_helo = 'toml.local'
allow_cleartext_imap = true
allow_cleartext_smtp = true
strict_tls = false

[agents.github]
timeout_ms = 22222
max_items = 22
max_body_bytes = 222222
cache_ttl_secs = 22
cache_persist_ttl_secs = 2222
allowlist = ['toml-gh.example']
base_url = 'https://toml-gh.example'
max_accounts = 2
aggregate_concurrency = 22
max_patch_bytes = 22222
max_diff_bytes = 222222
max_tree_entries = 2222
max_files_pages = 22

[agents.shortcut]
timeout_ms = 23333
max_items = 23
max_body_bytes = 233333
cache_ttl_secs = 23
allowlist = ['toml-sc.example']
base_url = 'https://toml-sc.example'
backlog_query = 'is:story toml'

[agents.local_fs]
allowed_roots = ['/toml/root-a', '/toml/root-b']
max_file_bytes = 244444
max_total_bytes = 2444444
max_files = 24
follow_symlinks = true
max_write_bytes = 24444
skip_dirs = ['toml-dist']
detect_project_dirs = false

[agents.local_exec]
allowed_commands = ['cargo', 'rg']
timeout_ms = 25555
max_output_bytes = 255555
output_tail_bytes = 25555
git_write_verbs = ['commit', 'push']

[agents.mcp]
servers = [{ name = 'toml', url = 'https://toml-mcp.example' }]
allowlist = ['toml-mcp.example']
allow_public = true
connect_timeout_ms = 26666
call_timeout_ms = 266666
schema_cache_secs = 26
max_output_bytes = 266666
max_schema_bytes = 2666666
max_servers_per_user = 26

[agents.metrics]
allowlist = ['toml-metrics.example']
allow_public = true
max_endpoints = 27
timeout_ms = 27777
max_response_bytes = 277777
";

/// Every knob's env var, set to a distinctive value (numeric = TOML
/// value + 100 000; strings = `env-` prefixed). Booleans follow the
/// same "distinct from the default" rule as the TOML fixture.
const ENV_MATRIX: &[(&str, &str)] = &[
    ("AGENTS_ENABLED", "false"),
    ("WEB_FETCH_ALLOW_PUBLIC", "true"),
    ("WEB_FETCH_ALLOWLIST", "env-wf-a.example,env-wf-b.example"),
    ("WEB_FETCH_MAX_BYTES", "211111"),
    ("WEB_FETCH_TIMEOUT_MS", "111111"),
    ("WEB_FETCH_USER_AGENT", "env-web-fetch"),
    ("WEATHER_API_KEY", "env-weather-key"),
    ("WEATHER_TIMEOUT_MS", "112222"),
    ("WEATHER_BASE_URL", "https://env-weather.example"),
    ("UNIT_CONVERT_TIMEOUT_MS", "113333"),
    ("WIKIPEDIA_TIMEOUT_MS", "114444"),
    ("WIKIPEDIA_BASE_URL", "https://env-wiki.example"),
    ("WIKIPEDIA_USER_AGENT", "env-wikipedia"),
    ("DICTIONARY_TIMEOUT_MS", "115555"),
    ("DICTIONARY_BASE_URL", "https://env-dict.example"),
    ("STOCK_API_KEY", "env-stock-key"),
    ("STOCK_TIMEOUT_MS", "116666"),
    ("STOCK_BASE_URL", "https://env-stock.example"),
    ("STOCK_REQUESTS_PER_MINUTE", "100016"),
    ("READ_DOCUMENT_TIMEOUT_MS", "117777"),
    ("READ_DOCUMENT_MAX_CHARS", "1177777"),
    ("READ_DOCUMENT_MAX_PAGES", "100017"),
    ("READ_DOCUMENT_MAX_PAGE_CHARS", "101777"),
    ("CALDAV_TIMEOUT_MS", "118888"),
    ("CALDAV_ALLOWLIST", "env-caldav.example"),
    ("CALDAV_MAX_EVENTS", "100018"),
    ("CALDAV_MAX_BODY_BYTES", "1188888"),
    ("X_TIMELINE_TIMEOUT_MS", "119999"),
    ("X_TIMELINE_MAX_POSTS", "100019"),
    ("X_TIMELINE_ALLOWLIST", "env-xt.example"),
    ("X_TIMELINE_CACHE_TTL_SECS", "100019"),
    ("X_TIMELINE_BASE_URL", "https://env-xt.example"),
    ("MEMORY_TOP_K", "100020"),
    ("EMAIL_TIMEOUT_MS", "121111"),
    ("EMAIL_IMAP_ALLOWLIST", "env-imap.example"),
    ("EMAIL_SMTP_ALLOWLIST", "env-smtp.example"),
    ("EMAIL_MAX_MESSAGES", "100021"),
    ("EMAIL_MAX_BODY_BYTES", "1211111"),
    ("EMAIL_MAX_ATTACHMENT_BYTES", "102111"),
    ("EMAIL_RECIPIENT_ALLOWLIST", "env-r@example.org"),
    ("EMAIL_DEFAULT_PROBE_HELO", "env.local"),
    ("EMAIL_ALLOW_CLEARTEXT_IMAP", "true"),
    ("EMAIL_ALLOW_CLEARTEXT_SMTP", "true"),
    ("EMAIL_STRICT_TLS", "false"),
    ("GITHUB_AGENT_TIMEOUT_MS", "122222"),
    ("GITHUB_AGENT_MAX_ITEMS", "100022"),
    ("GITHUB_AGENT_MAX_BODY_BYTES", "1222222"),
    ("GITHUB_AGENT_CACHE_TTL_SECS", "100022"),
    ("GITHUB_AGENT_CACHE_PERSIST_TTL_SECS", "102222"),
    ("GITHUB_AGENT_ALLOWLIST", "env-gh.example"),
    ("GITHUB_AGENT_BASE_URL", "https://env-gh.example"),
    ("GITHUB_AGENT_MAX_ACCOUNTS", "100002"),
    ("GITHUB_AGENT_AGGREGATE_CONCURRENCY", "100022"),
    ("GITHUB_AGENT_MAX_PATCH_BYTES", "102222"),
    ("GITHUB_AGENT_MAX_DIFF_BYTES", "1222222"),
    ("GITHUB_AGENT_MAX_TREE_ENTRIES", "102222"),
    ("GITHUB_AGENT_MAX_FILES_PAGES", "100022"),
    ("SHORTCUT_AGENT_TIMEOUT_MS", "123333"),
    ("SHORTCUT_AGENT_MAX_ITEMS", "100023"),
    ("SHORTCUT_AGENT_MAX_BODY_BYTES", "1233333"),
    ("SHORTCUT_AGENT_CACHE_TTL_SECS", "100023"),
    ("SHORTCUT_AGENT_ALLOWLIST", "env-sc.example"),
    ("SHORTCUT_AGENT_BASE_URL", "https://env-sc.example"),
    ("SHORTCUT_AGENT_BACKLOG_QUERY", "is:story env"),
    ("LOCAL_FS_ALLOWED_ROOTS", "/env/root-a,/env/root-b"),
    ("LOCAL_FS_MAX_FILE_BYTES", "1244444"),
    ("LOCAL_FS_MAX_TOTAL_BYTES", "12444444"),
    ("LOCAL_FS_MAX_FILES", "100024"),
    ("LOCAL_FS_FOLLOW_SYMLINKS", "true"),
    ("LOCAL_FS_MAX_WRITE_BYTES", "102444"),
    ("LOCAL_FS_SKIP_DIRS", "env-dist"),
    ("LOCAL_FS_DETECT_PROJECT_DIRS", "false"),
    ("LOCAL_EXEC_ALLOWED_COMMANDS", "cargo,rg"),
    ("LOCAL_EXEC_TIMEOUT_MS", "125555"),
    ("LOCAL_EXEC_MAX_OUTPUT_BYTES", "1255555"),
    ("LOCAL_EXEC_OUTPUT_TAIL_BYTES", "102555"),
    ("LOCAL_EXEC_GIT_WRITE_VERBS", "commit,push"),
    (
        "MCP_SERVERS",
        r#"[{"name":"envsrv","url":"https://env-mcp.example"}]"#,
    ),
    ("MCP_ALLOWLIST", "env-mcp.example"),
    ("MCP_ALLOW_PUBLIC", "true"),
    ("MCP_CONNECT_TIMEOUT_MS", "126666"),
    ("MCP_CALL_TIMEOUT_MS", "1266666"),
    ("MCP_SCHEMA_CACHE_SECS", "100026"),
    ("MCP_MAX_OUTPUT_BYTES", "1266666"),
    ("MCP_MAX_SCHEMA_BYTES", "12666666"),
    ("MCP_MAX_SERVERS_PER_USER", "100026"),
    ("METRICS_ALLOWLIST", "env-metrics.example"),
    ("METRICS_ALLOW_PUBLIC", "false"),
    ("METRICS_MAX_ENDPOINTS", "100027"),
    ("METRICS_TIMEOUT_MS", "127777"),
    ("METRICS_MAX_RESPONSE_BYTES", "1277777"),
];

fn parse_fixture() -> TomlConfig {
    toml::from_str(FULL_TOML).expect("TOML fixture parses")
}

fn set_env() {
    for (key, value) in ENV_MATRIX {
        // Safety: this is the only test in this binary that touches
        // the environment, and the scenarios run sequentially inside
        // one `#[test]` fn.
        unsafe { std::env::set_var(key, value) };
    }
}

fn clear_env() {
    for (key, _) in ENV_MATRIX {
        unsafe { std::env::remove_var(key) };
    }
}

/// Strip the struct type names from a `Debug` rendering so the
/// golden pins field names + values only. The unification refactor
/// renames the server mirror structs (`WebFetchConfig` →
/// `WebFetchAgentConfig`) without changing the resolved contract;
/// the nesting indentation is preserved, so a value drift still
/// fails. Idempotent — already-normalized text is unchanged.
fn strip_type_names(debug: &str) -> String {
    debug
        .lines()
        .map(|line| {
            if !line.ends_with(" {") {
                return line.to_string();
            }
            match line.rfind(": ") {
                // `    web_fetch: WebFetchConfig {` → `    web_fetch: {`
                Some(pos) => format!("{}{{", &line[..pos + 2]),
                // Top-level `AgentConfig {` → `{`
                None => "{".to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn agent_config_resolution_parity_snapshot() {
    clear_env();

    // Scenario 1: defaults.
    let defaults = AgentConfig::from_env_with_toml(None).expect("defaults parse");

    // Scenario 2: TOML only.
    let toml = parse_fixture();
    let toml_only =
        AgentConfig::from_env_with_toml(toml.agents.as_ref()).expect("TOML fixture parses");

    // Scenario 3: env only.
    set_env();
    let env_only = AgentConfig::from_env_with_toml(None).expect("env matrix parses");

    // Scenario 4: env + TOML — env wins everywhere, so the result
    // must equal scenario 3 byte-for-byte.
    let precedence =
        AgentConfig::from_env_with_toml(toml.agents.as_ref()).expect("env+TOML parses");
    clear_env();

    let out = format!(
        "=== DEFAULTS ===\n{defaults:#?}\n=== TOML ===\n{toml_only:#?}\n=== ENV ===\n{env_only:#?}\n=== PRECEDENCE ===\n{precedence:#?}\n"
    );
    if std::env::var_os("PARITY_CAPTURE").is_some() {
        println!("{}", strip_type_names(&out));
        return;
    }
    assert_eq!(
        strip_type_names(&format!("{precedence:#?}")),
        strip_type_names(&format!("{env_only:#?}")),
        "env must win over TOML everywhere (precedence scenario)"
    );
    assert_eq!(
        strip_type_names(&format!("{defaults:#?}")),
        strip_type_names(GOLDEN_DEFAULTS),
        "defaults snapshot"
    );
    assert_eq!(
        strip_type_names(&format!("{toml_only:#?}")),
        strip_type_names(GOLDEN_TOML),
        "TOML snapshot"
    );
    assert_eq!(
        strip_type_names(&format!("{env_only:#?}")),
        strip_type_names(GOLDEN_ENV),
        "env snapshot"
    );
}

const GOLDEN_DEFAULTS: &str = r#"{
    enabled: true,
    web_fetch: {
        allow_public: false,
        allowlist: [],
        max_bytes: 2097152,
        timeout_ms: 30000,
        user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36",
    },
    weather: {
        api_key: "",
        timeout_ms: 8000,
        base_url: "https://api.weatherapi.com",
    },
    unit_convert: {
        timeout_ms: 5000,
    },
    wikipedia: {
        timeout_ms: 5000,
        base_url: "https://en.wikipedia.org/api/rest_v1",
        user_agent: "nagent-wikipedia-agent/0.1.0",
    },
    dictionary: {
        timeout_ms: 5000,
        base_url: "https://api.dictionaryapi.dev/api/v2",
    },
    stock: {
        timeout_ms: 8000,
        api_key: "",
        base_url: "https://api.twelvedata.com",
        requests_per_minute: 8,
    },
    read_document: {
        timeout_ms: 5000,
        max_extracted_chars: 100000,
        max_pages_per_call: 20,
        max_page_chars_per_call: 20000,
    },
    caldav: {
        timeout_ms: 15000,
        allowlist: [],
        max_events: 250,
        max_body_bytes: 2097152,
    },
    x_timeline: {
        timeout_ms: 8000,
        max_posts: 20,
        allowlist: [
            "api.x.com",
            "x.com",
        ],
        cache_ttl_secs: 60,
        base_url: "https://api.x.com",
    },
    memory: {
        recalled_top_k: 10,
    },
    skills: {
        enabled: true,
        max_skills_per_user: 64,
        max_body_bytes: 32768,
        max_listed: 8,
        max_block_bytes: 2048,
    },
    email: {
        agent: {
            timeout_ms: 15000,
            max_messages_per_call: 100,
            max_body_bytes: 2097152,
            max_attachment_bytes: 0,
            recipient_allowlist: [],
            default_probe_helo: "nagent.local",
            imap_allowlist: [],
            smtp_allowlist: [],
        },
        allow_cleartext_imap: false,
        allow_cleartext_smtp: false,
        strict_tls: true,
    },
    github: {
        timeout_ms: 10000,
        max_items: 100,
        max_body_bytes: 65536,
        cache_ttl_secs: 60,
        cache_persist_ttl_secs: 3600,
        allowlist: [
            "api.github.com",
        ],
        base_url: "https://api.github.com",
        max_accounts: 8,
        aggregate_concurrency: 4,
        max_patch_bytes: 8192,
        max_diff_bytes: 262144,
        max_tree_entries: 2000,
        max_files_pages: 3,
    },
    shortcut: {
        timeout_ms: 10000,
        max_items: 200,
        max_body_bytes: 65536,
        cache_ttl_secs: 60,
        allowlist: [
            "api.app.shortcut.com",
        ],
        base_url: "https://api.app.shortcut.com/api/v3",
        backlog_query: "is:story is:backlog !is:archived",
    },
    local_fs: {
        allowed_roots: [],
        max_file_bytes: 262144,
        max_total_bytes: 2097152,
        max_files: 500,
        follow_symlinks: false,
        max_write_bytes: 262144,
        skip_dirs: [],
        detect_project_dirs: true,
    },
    local_exec: {
        allowed_commands: [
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
        ],
        timeout_ms: 60000,
        max_output_bytes: 65536,
        output_tail_bytes: 16384,
        git_write_verbs: [],
    },
    mcp: {
        servers: [],
        allowlist: [],
        allow_public: false,
        connect_timeout_ms: 10000,
        call_timeout_ms: 60000,
        schema_cache_secs: 300,
        max_output_bytes: 65536,
        max_schema_bytes: 262144,
        max_servers_per_user: 16,
    },
    metrics: {
        allowlist: [],
        allow_public: false,
        max_endpoints: 8,
        timeout_ms: 30000,
        max_response_bytes: 524288,
    },
    sandboxes: {
        sandbox_enabled: false,
        allowed_commands: [],
        git_write_verbs: [],
    },
}"#;

const GOLDEN_TOML: &str = r#"{
    enabled: false,
    web_fetch: {
        allow_public: true,
        allowlist: [
            "toml-wf-a.example",
            "toml-wf-b.example",
        ],
        max_bytes: 111111,
        timeout_ms: 11111,
        user_agent: "toml-web-fetch",
    },
    weather: {
        api_key: "toml-weather-key",
        timeout_ms: 12222,
        base_url: "https://toml-weather.example",
    },
    unit_convert: {
        timeout_ms: 13333,
    },
    wikipedia: {
        timeout_ms: 14444,
        base_url: "https://toml-wiki.example",
        user_agent: "toml-wikipedia",
    },
    dictionary: {
        timeout_ms: 15555,
        base_url: "https://toml-dict.example",
    },
    stock: {
        timeout_ms: 16666,
        api_key: "toml-stock-key",
        base_url: "https://toml-stock.example",
        requests_per_minute: 16,
    },
    read_document: {
        timeout_ms: 17777,
        max_extracted_chars: 177777,
        max_pages_per_call: 17,
        max_page_chars_per_call: 17777,
    },
    caldav: {
        timeout_ms: 18888,
        allowlist: [
            "toml-caldav.example",
        ],
        max_events: 18,
        max_body_bytes: 188888,
    },
    x_timeline: {
        timeout_ms: 19999,
        max_posts: 19,
        allowlist: [
            "toml-xt.example",
        ],
        cache_ttl_secs: 19,
        base_url: "https://toml-xt.example",
    },
    memory: {
        recalled_top_k: 20,
    },
    skills: {
        enabled: true,
        max_skills_per_user: 64,
        max_body_bytes: 32768,
        max_listed: 8,
        max_block_bytes: 2048,
    },
    email: {
        agent: {
            timeout_ms: 21111,
            max_messages_per_call: 21,
            max_body_bytes: 211111,
            max_attachment_bytes: 21111,
            recipient_allowlist: [
                "toml-r@example.org",
            ],
            default_probe_helo: "toml.local",
            imap_allowlist: [
                "toml-imap.example",
            ],
            smtp_allowlist: [
                "toml-smtp.example",
            ],
        },
        allow_cleartext_imap: true,
        allow_cleartext_smtp: true,
        strict_tls: false,
    },
    github: {
        timeout_ms: 22222,
        max_items: 22,
        max_body_bytes: 222222,
        cache_ttl_secs: 22,
        cache_persist_ttl_secs: 2222,
        allowlist: [
            "toml-gh.example",
        ],
        base_url: "https://toml-gh.example",
        max_accounts: 2,
        aggregate_concurrency: 22,
        max_patch_bytes: 22222,
        max_diff_bytes: 222222,
        max_tree_entries: 2222,
        max_files_pages: 22,
    },
    shortcut: {
        timeout_ms: 23333,
        max_items: 23,
        max_body_bytes: 233333,
        cache_ttl_secs: 23,
        allowlist: [
            "toml-sc.example",
        ],
        base_url: "https://toml-sc.example",
        backlog_query: "is:story toml",
    },
    local_fs: {
        allowed_roots: [
            "/toml/root-a",
            "/toml/root-b",
        ],
        max_file_bytes: 244444,
        max_total_bytes: 2444444,
        max_files: 24,
        follow_symlinks: true,
        max_write_bytes: 24444,
        skip_dirs: [
            "toml-dist",
        ],
        detect_project_dirs: false,
    },
    local_exec: {
        allowed_commands: [
            "cargo",
            "rg",
        ],
        timeout_ms: 25555,
        max_output_bytes: 255555,
        output_tail_bytes: 25555,
        git_write_verbs: [
            "commit",
        ],
    },
    mcp: {
        servers: [
{
                name: "toml",
                url: "https://toml-mcp.example",
                token: None,
                tool_allowlist: [],
                host_allowlist: [],
                enabled: true,
            },
        ],
        allowlist: [
            "toml-mcp.example",
        ],
        allow_public: true,
        connect_timeout_ms: 26666,
        call_timeout_ms: 266666,
        schema_cache_secs: 26,
        max_output_bytes: 266666,
        max_schema_bytes: 2666666,
        max_servers_per_user: 26,
    },
    metrics: {
        allowlist: [
            "toml-metrics.example",
        ],
        allow_public: true,
        max_endpoints: 27,
        timeout_ms: 27777,
        max_response_bytes: 277777,
    },
    sandboxes: {
        sandbox_enabled: false,
        allowed_commands: [],
        git_write_verbs: [],
    },
}"#;

const GOLDEN_ENV: &str = r#"{
    enabled: false,
    web_fetch: {
        allow_public: true,
        allowlist: [
            "env-wf-a.example",
            "env-wf-b.example",
        ],
        max_bytes: 211111,
        timeout_ms: 111111,
        user_agent: "env-web-fetch",
    },
    weather: {
        api_key: "env-weather-key",
        timeout_ms: 112222,
        base_url: "https://env-weather.example",
    },
    unit_convert: {
        timeout_ms: 113333,
    },
    wikipedia: {
        timeout_ms: 114444,
        base_url: "https://env-wiki.example",
        user_agent: "env-wikipedia",
    },
    dictionary: {
        timeout_ms: 115555,
        base_url: "https://env-dict.example",
    },
    stock: {
        timeout_ms: 116666,
        api_key: "env-stock-key",
        base_url: "https://env-stock.example",
        requests_per_minute: 100016,
    },
    read_document: {
        timeout_ms: 117777,
        max_extracted_chars: 1177777,
        max_pages_per_call: 100017,
        max_page_chars_per_call: 101777,
    },
    caldav: {
        timeout_ms: 118888,
        allowlist: [
            "env-caldav.example",
        ],
        max_events: 100018,
        max_body_bytes: 1188888,
    },
    x_timeline: {
        timeout_ms: 119999,
        max_posts: 100019,
        allowlist: [
            "env-xt.example",
        ],
        cache_ttl_secs: 100019,
        base_url: "https://env-xt.example",
    },
    memory: {
        recalled_top_k: 64,
    },
    skills: {
        enabled: true,
        max_skills_per_user: 64,
        max_body_bytes: 32768,
        max_listed: 8,
        max_block_bytes: 2048,
    },
    email: {
        agent: {
            timeout_ms: 121111,
            max_messages_per_call: 100021,
            max_body_bytes: 1211111,
            max_attachment_bytes: 102111,
            recipient_allowlist: [
                "env-r@example.org",
            ],
            default_probe_helo: "env.local",
            imap_allowlist: [
                "env-imap.example",
            ],
            smtp_allowlist: [
                "env-smtp.example",
            ],
        },
        allow_cleartext_imap: true,
        allow_cleartext_smtp: true,
        strict_tls: false,
    },
    github: {
        timeout_ms: 122222,
        max_items: 100022,
        max_body_bytes: 1222222,
        cache_ttl_secs: 100022,
        cache_persist_ttl_secs: 102222,
        allowlist: [
            "env-gh.example",
        ],
        base_url: "https://env-gh.example",
        max_accounts: 100002,
        aggregate_concurrency: 100022,
        max_patch_bytes: 102222,
        max_diff_bytes: 1222222,
        max_tree_entries: 102222,
        max_files_pages: 100022,
    },
    shortcut: {
        timeout_ms: 123333,
        max_items: 100023,
        max_body_bytes: 1233333,
        cache_ttl_secs: 100023,
        allowlist: [
            "env-sc.example",
        ],
        base_url: "https://env-sc.example",
        backlog_query: "is:story env",
    },
    local_fs: {
        allowed_roots: [
            "/env/root-a",
            "/env/root-b",
        ],
        max_file_bytes: 1244444,
        max_total_bytes: 12444444,
        max_files: 100024,
        follow_symlinks: true,
        max_write_bytes: 102444,
        skip_dirs: [
            "env-dist",
        ],
        detect_project_dirs: false,
    },
    local_exec: {
        allowed_commands: [
            "cargo",
            "rg",
        ],
        timeout_ms: 125555,
        max_output_bytes: 1255555,
        output_tail_bytes: 102555,
        git_write_verbs: [
            "commit",
        ],
    },
    mcp: {
        servers: [
{
                name: "envsrv",
                url: "https://env-mcp.example",
                token: None,
                tool_allowlist: [],
                host_allowlist: [],
                enabled: true,
            },
        ],
        allowlist: [
            "env-mcp.example",
        ],
        allow_public: true,
        connect_timeout_ms: 126666,
        call_timeout_ms: 1266666,
        schema_cache_secs: 100026,
        max_output_bytes: 1266666,
        max_schema_bytes: 12666666,
        max_servers_per_user: 100026,
    },
    metrics: {
        allowlist: [
            "env-metrics.example",
        ],
        allow_public: false,
        max_endpoints: 100027,
        timeout_ms: 127777,
        max_response_bytes: 1277777,
    },
    sandboxes: {
        sandbox_enabled: false,
        allowed_commands: [],
        git_write_verbs: [],
    },
}"#;
