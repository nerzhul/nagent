//! `server` — top-level `Config`, `ConfigError`, and the
//! env/TOML merge helpers used by every section.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::config::agents::AgentConfig;
use crate::config::allowed_origins::AllowedOriginsConfig;
use crate::config::auth::AuthConfig;
use crate::config::blueprints::BlueprintsConfig;
use crate::config::chat::ChatConfig;
use crate::config::consolidation::ConsolidationConfig;
use crate::config::documents::DocumentsConfig;
use crate::config::egress::EgressConfig;
use crate::config::env_opt;
use crate::config::file::{TomlConfig, merge_toml_configs};
use crate::config::limits::LimitsConfig;
use crate::config::llm::{LlmConfig, llm_config_from_env_with_toml};
use crate::config::monitors::MonitorsConfig;
use crate::config::outbound_webhooks::OutboundWebhooksConfig;
use crate::config::ratelimit::RateLimitConfig;
use crate::config::reminders::RemindersConfig;
use crate::config::sandboxes::SandboxesConfig;
use crate::config::scheduler::SchedulerConfig;
use crate::config::shortcut_oauth::ShortcutOAuthConfig;
use crate::config::specs::SpecsConfig;
use crate::config::trusted_proxies::TrustedProxiesConfig;
use crate::config::voice_external::VoiceConfig;
use crate::config::webhooks::WebhooksConfig;
use crate::config::x_oauth::XOAuthConfig;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: SocketAddr,
    /// Optional LLM/Ollama proxy config. When `llm.enabled` is `false`
    /// only the instance-wide `internal` provider is disabled — the
    /// `/v1/*` routes stay registered and per-user providers keep
    /// working. Use [`Config::chat`] to turn the chat UI off entirely.
    pub llm: LlmConfig,
    /// Discussion-mode chat master switch. When `chat.enabled` is
    /// `false` the `/api/features` JSON exposes `chat: false` and the
    /// frontend hides the chat UI. Defaults to `true`.
    pub chat: ChatConfig,
    /// Configuration for server-side chat agents (`web_fetch` and
    /// future tools). The `enabled` flag controls whether the
    /// read-only `/v1/agents*` catalog routes are wired and whether
    /// the LLM proxy injects a `tools` array; the per-agent configs
    /// are honoured whenever `enabled` is true, even when the LLM
    /// proxy itself is off.
    pub agents: AgentConfig,
    /// HTTP transport guardrails (`[server.limits]`: request timeout,
    /// body limit).
    pub limits: LimitsConfig,
    /// Per-source-IP rate limit for the LLM proxy (`/v1/*`). Loopback
    /// IPs always bypass.
    pub rate_limit: RateLimitConfig,
    /// Trusted-proxy CIDR list When non-empty
    /// the rate-limit resolver will honour the `X-Forwarded-For`
    /// header for connections whose peer IP is in the list.
    /// Empty by default — operators behind a reverse proxy must
    /// opt in via `[server].trusted_proxies.cidr` (or
    /// `NAGENT_TRUSTED_PROXIES`).
    pub trusted_proxies: TrustedProxiesConfig,
    /// Optional authentication & user-identity subsystem . When
    /// `auth.enabled` is `false` the server keeps the single
    /// user trust boundary: no login routes, no `/api/me`, no
    /// `RequireAuth` layer. Compiled only when the `auth` cargo
    /// feature is enabled — when the feature is off, this is an
    /// inert default config (always `enabled = false`).
    pub auth: AuthConfig,
    /// Discussion-mode document uploads + the `read_document` LLM
    /// tool. Master switch + the per-knob limits. The module is
    /// always compiled so a build without the `documents` cargo
    /// feature still parses the section; the runtime flag controls
    /// whether the `/v1/documents*` routes are mounted and the
    /// `read_document` agent is registered.
    pub documents: DocumentsConfig,
    /// Blueprint pipelines + tasks. Master
    /// switch + the per-knob limits; controls whether the
    /// `/api/blueprints*` and `/api/tasks*` routes are mounted.
    pub blueprints: BlueprintsConfig,
    /// Cron scheduler over tasks. Master
    /// switch + supervisor knobs; controls whether the schedule routes
    /// are mounted and the boot supervisor is spawned. Requires
    /// `blueprints` to be on (schedules run tasks).
    pub scheduler: SchedulerConfig,
    /// Polling monitors over tasks. Master
    /// switch + supervisor knobs; controls whether the monitor routes
    /// are mounted and the boot supervisor is spawned. Requires
    /// `blueprints` to be on (monitors run tasks).
    pub monitors: MonitorsConfig,
    /// Spec-first loop. Master switch +
    /// write caps; controls whether the `/api/specs*` routes and the
    /// `spec_write` chat tool source are wired.
    pub specs: SpecsConfig,
    /// PM3 memory consolidation job. Opt-in
    /// master switch + interval + the LLM-adjudication privacy switch;
    /// controls whether the consolidation supervisor is spawned.
    pub consolidation: ConsolidationConfig,
    /// Inbound webhook receiver `POST /api/webhooks/{source}` (plan
    /// 1796658886857 Axis 3 §3.4 item 1). Master switch,
    /// body cap and the per-source HMAC secrets. The route is mounted
    /// only when `webhooks.enabled` AND the auth DB is reachable (the
    /// repo → owner mapping reads the per-user vault).
    pub webhooks: WebhooksConfig,
    /// Per-user outbound webhook delivery targets (X13). Master switch
    /// and the egress guard knobs (`allowlist` empty = no delivery,
    /// fail-closed). The dispatcher is built with the blueprints state
    /// (a run finishing is the event source) and the
    /// `/api/outbound-webhooks*` routes mount only when `enabled` is
    /// true AND the auth DB is reachable.
    pub outbound_webhooks: OutboundWebhooksConfig,
    /// `[server].allowed_origins` — operator-supplied allow-list
    /// for the `Origin` / `Host` header checks (plan S-2). When
    /// empty, the allow-list is derived from `bind_addr` so the
    /// historical dev workflow keeps working on loopback binds.
    pub allowed_origins: AllowedOriginsConfig,
    /// `[x_oauth]` — X (Twitter) OAuth 2.0 PKCE flow config.
    /// Top-level (not under `[auth.*]`)
    /// because the X flow is a per-user integration, not a
    /// nagent login backend. The routes are mounted only when
    /// `x_oauth.enabled = true` AND `x_oauth.client_id` is
    /// non-empty AND the `x-agent` cargo feature is on.
    pub x_oauth: XOAuthConfig,
    /// `[shortcut_oauth]` — Shortcut OAuth 2.0 (agent-app
    /// install) flow config. Same top-level posture as
    /// `[x_oauth]`: a per-user integration, not a nagent login
    /// backend. The routes are mounted only when
    /// `shortcut_oauth.enabled = true` AND
    /// `shortcut_oauth.client_id` is non-empty AND the
    /// `shortcut-api` cargo feature is on.
    pub shortcut_oauth: ShortcutOAuthConfig,
    /// `[voice]` section — external voice-service split (plan
    /// 1791998742957). `[voice.external]` is REQUIRED: this binary
    /// serves no voice route itself, so boot fails when the section
    /// is missing or its `shared_secret` is too short.
    pub voice: VoiceConfig,
    /// `[sandboxes]` — per-user filesystem dev sandboxes (plan
    /// 1796759253278). Controls whether the
    /// `/api/sandboxes*` routes are mounted, the Sandboxes tab /
    /// composer pill show up (`/api/features`), and whether the
    /// `local_*` tools accept a per-request sandbox root. Boot fails
    /// when `enabled = true` without `base_dir` (fail-closed, enforced
    /// in `SandboxesConfig::from_env_with_toml`).
    pub sandboxes: SandboxesConfig,
    /// `[reminders]` — the L1 reminders + timers + activity-center
    /// subsystem. Master
    /// switch + supervisor / cap knobs; controls whether the
    /// `/api/reminders*`, `/api/timers*` and `/api/events` routes are
    /// mounted, whether the boot supervisor is spawned, and whether
    /// the `reminder_*` / `timer_*` agents get their sources wired.
    /// Requires the auth DB (reminders are per-user rows).
    pub reminders: RemindersConfig,
    /// `[egress]` — outbound circuit-breaker knobs (AR1). The breaker
    /// is installed once at boot (`app::build_app`) and picked up by
    /// every `nagent_support::egress::EgressClient` at construction.
    pub egress: EgressConfig,
}

impl Config {
    /// Load configuration from environment variables only.
    ///
    /// Backwards-compatible entry point for tests and binaries that do
    /// not need a TOML overlay — internally equivalent to
    /// [`Config::from_env_with_toml`] with `None`.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_with_toml(None)
    }

    /// Load configuration from env vars with an optional TOML overlay.
    ///
    /// For every knob the precedence is: env var > TOML > default.
    /// Missing TOML file is the caller's responsibility (use
    /// [`Config::load`] to centralise the file-read step).
    pub fn from_env_with_toml(toml: Option<&TomlConfig>) -> Result<Self, ConfigError> {
        // Best-effort .env load; missing file is fine in production.
        let _ = dotenvy::dotenv();

        let server = toml.and_then(|t| t.server.as_ref());

        let bind_addr = resolve_bind_addr(
            env_opt("BIND_ADDR").as_deref(),
            server.and_then(|s| s.bind_addr.as_deref()),
        )?;

        let limits = LimitsConfig::from_env_with_toml(server.and_then(|s| s.limits.as_ref()))?;
        let llm = llm_config_from_env_with_toml(toml.and_then(|t| t.llm.as_ref()))?;
        let mut agents = AgentConfig::from_env_with_toml(toml.and_then(|t| t.agents.as_ref()))?;
        let chat = ChatConfig::from_env_with_toml(toml.and_then(|t| t.chat.as_ref()))?;
        let rate_limit =
            RateLimitConfig::from_env_with_toml(server.and_then(|s| s.rate_limits.as_ref()))?;
        let trusted_proxies = TrustedProxiesConfig::from_env_with_toml(
            server.and_then(|s| s.trusted_proxies.as_ref()),
        )?;
        let auth = AuthConfig::from_env_with_toml(toml.and_then(|t| t.auth.as_ref()))?;
        let documents =
            DocumentsConfig::from_env_with_toml(toml.and_then(|t| t.documents.as_ref()))?;
        let blueprints =
            BlueprintsConfig::from_env_with_toml(toml.and_then(|t| t.blueprints.as_ref()))?;
        let scheduler =
            SchedulerConfig::from_env_with_toml(toml.and_then(|t| t.scheduler.as_ref()))?;
        let monitors = MonitorsConfig::from_env_with_toml(toml.and_then(|t| t.monitors.as_ref()))?;
        let specs = SpecsConfig::from_env_with_toml(toml.and_then(|t| t.specs.as_ref()))?;
        let consolidation =
            ConsolidationConfig::from_env_with_toml(toml.and_then(|t| t.consolidation.as_ref()))?;
        let webhooks = WebhooksConfig::from_env_with_toml(toml.and_then(|t| t.webhooks.as_ref()))?;
        let outbound_webhooks = OutboundWebhooksConfig::from_env_with_toml(
            toml.and_then(|t| t.outbound_webhooks.as_ref()),
        )?;
        let allowed_origins = AllowedOriginsConfig::from_env_with_toml(
            server.and_then(|s| s.allowed_origins.as_ref()),
        )?;
        let x_oauth = XOAuthConfig::from_env_with_toml(toml.and_then(|t| t.x_oauth.as_ref()))?;
        let shortcut_oauth =
            ShortcutOAuthConfig::from_env_with_toml(toml.and_then(|t| t.shortcut_oauth.as_ref()))?;
        let voice = VoiceConfig::from_env_with_toml(
            toml.and_then(|t| t.voice.as_ref())
                .and_then(|v| v.external.as_ref()),
        )?;
        let sandboxes =
            SandboxesConfig::from_env_with_toml(toml.and_then(|t| t.sandboxes.as_ref()))?;
        let reminders =
            RemindersConfig::from_env_with_toml(toml.and_then(|t| t.reminders.as_ref()))?;
        let egress = EgressConfig::from_env_with_toml(toml.and_then(|t| t.egress.as_ref()))?;
        agents.sandboxes = nagent_agents::SandboxAgentConfig {
            sandbox_enabled: sandboxes.enabled,
            allowed_commands: sandboxes.allowed_commands.clone(),
            git_write_verbs: sandboxes.git_write_verbs.clone(),
        };
        // the top-level `[skills]` section
        // feeds the runtime knobs (block caps) and the agent
        // registry's master switch (`AgentConfigs.skills.enabled`).
        agents.skills = crate::config::agents::SkillsConfig::from_env_with_toml(
            toml.and_then(|t| t.skills.as_ref()),
        )?;

        Ok(Self {
            bind_addr,
            limits,
            rate_limit,
            trusted_proxies,
            llm,
            chat,
            agents,
            auth,
            documents,
            blueprints,
            scheduler,
            monitors,
            specs,
            consolidation,
            webhooks,
            outbound_webhooks,
            allowed_origins,
            x_oauth,
            shortcut_oauth,
            voice,
            sandboxes,
            reminders,
            egress,
        })
    }

    /// Top-level entry point used by `main`: reads the optional
    /// TOML file(s) and builds the [`Config`] from the combined
    /// `env > toml > default` precedence chain.
    ///
    /// File discovery depends on whether an explicit `--config PATH`
    /// was supplied via the CLI (parsed by `cli::Cli`):
    ///
    /// - `Some(path)` — load only that file (operator-chosen,
    ///   bypasses the layered discovery). Useful for tests,
    ///   container setups, and debugging.
    /// - `None` — layer the system file (`/etc/nagent/config.toml`)
    ///   under the XDG user file
    ///   (`$XDG_CONFIG_HOME/nagent/config.toml` or
    ///   `~/.config/nagent/config.toml`). Missing files are silently
    ///   skipped; only parse / read errors are reported.
    ///
    /// In both cases, environment variables (including `.env`
    /// values) still win over whatever the file(s) provided.
    pub fn load(config_path: Option<&Path>) -> Result<Self, ConfigError> {
        let toml = match config_path {
            Some(path) => Some(load_toml(path)?),
            None => load_layered_default_config()?,
        };
        Self::from_env_with_toml(toml.as_ref())
    }
}

/// System-wide config path. Loaded first when no `--config` is given
/// so it acts as the distribution default. On Debian-style distros this
/// matches the FHS `/etc/<package>/` convention.
const SYSTEM_CONFIG_PATH: &str = "/etc/nagent/config.toml";

/// Build the default layered config from the system path and the XDG
/// user path. Missing files are silently skipped; only a file that
/// *exists but is unreadable or unparseable* surfaces an error, with
/// its path in the error message so the operator can fix it.
fn load_layered_default_config() -> Result<Option<TomlConfig>, ConfigError> {
    // Discovery order = precedence order (earlier files are overridden
    // by later ones). `None` after the loop means no file existed →
    // behave exactly like the no-TOML path.
    let mut paths: Vec<PathBuf> = vec![PathBuf::from(SYSTEM_CONFIG_PATH)];
    if let Some(xdg) = xdg_config_path() {
        paths.push(xdg);
    }

    let mut merged: Option<TomlConfig> = None;
    for path in paths {
        if !path.exists() {
            continue;
        }
        let next = load_toml(&path)?;
        merged = Some(match merged {
            Some(prev) => merge_toml_configs(&prev, &next),
            None => next,
        });
    }
    Ok(merged)
}

/// Resolve the XDG user config path: `$XDG_CONFIG_HOME/nagent/config.toml`,
/// falling back to `$HOME/.config/nagent/config.toml` when
/// `XDG_CONFIG_HOME` is unset or empty (per the XDG Base Directory
/// spec). Returns `None` when neither variable is set — Linux servers
/// and stripped-down CI containers often omit `HOME`.
fn xdg_config_path() -> Option<PathBuf> {
    xdg_config_path_from(
        env_opt("XDG_CONFIG_HOME").as_deref(),
        env_opt("HOME").as_deref(),
    )
}

/// Pure variant of [`xdg_config_path`] for unit tests: takes the env
/// values as parameters so the function stays free of process-global
/// env mutation.
fn xdg_config_path_from(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match xdg_config_home {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(home?).join(".config"),
    };
    Some(base.join("nagent").join("config.toml"))
}

/// Test seam for [`xdg_config_path_from`]: re-exported as a
/// `pub(crate)` helper so the tests in `crate::config::tests` can
/// drive it without going through process-global env vars.
#[cfg(test)]
pub(crate) fn xdg_config_path_from_for_test(
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    xdg_config_path_from(xdg_config_home, home)
}

/// Test seam for [`load_layered_default_config`]: identical logic
/// but takes the candidate paths as an argument so unit tests can
/// point at writable temp dirs instead of `/etc/nagent/`.
#[cfg(test)]
pub(crate) fn load_layered_paths_for_test(
    paths: &[PathBuf],
) -> Result<Option<TomlConfig>, ConfigError> {
    let mut merged: Option<TomlConfig> = None;
    for path in paths {
        if !path.exists() {
            continue;
        }
        let next = load_toml(path)?;
        merged = Some(match merged {
            Some(prev) => merge_toml_configs(&prev, &next),
            None => next,
        });
    }
    Ok(merged)
}

/// Read and parse the TOML config file, wrapping
/// [`crate::config::file::ConfigFileError`] into the unified
/// [`ConfigError`] enum so callers only deal with one error type.
fn load_toml(path: &Path) -> Result<TomlConfig, ConfigError> {
    TomlConfig::from_file(path)
        .map_err(|e| ConfigError::InvalidConfigFile(path.display().to_string(), e.to_string()))
}

/// Resolve the bind address: env > TOML > `0.0.0.0:8080`.
pub(crate) fn resolve_bind_addr(
    env_value: Option<&str>,
    toml_value: Option<&str>,
) -> Result<SocketAddr, ConfigError> {
    const DEFAULT: &str = "0.0.0.0:8080";
    match env_value {
        Some(v) => v
            .parse::<SocketAddr>()
            .map_err(|e: std::net::AddrParseError| ConfigError::InvalidBindAddr(e.to_string())),
        None => toml_value
            .unwrap_or(DEFAULT)
            .parse::<SocketAddr>()
            .map_err(|e: std::net::AddrParseError| ConfigError::InvalidBindAddr(e.to_string())),
    }
}

/// Errors produced by [`Config::from_env`], [`Config::from_env_with_toml`]
/// and [`Config::load`].
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid BIND_ADDR: {0}")]
    InvalidBindAddr(String),
    #[error("invalid env var {0}: {1}")]
    InvalidEnv(String, String),
    /// Reading or parsing the file passed via `--config` failed. The
    /// path is included so the operator sees exactly which file the
    /// binary tried to open.
    #[error("invalid config file {0}: {1}")]
    InvalidConfigFile(String, String),
    /// The auth section is enabled but is missing or invalid. We
    /// surface this as a separate variant so the operator gets a
    /// pointed message rather than a generic "invalid env var".
    #[error("invalid auth config: {0}")]
    InvalidAuth(String),
    /// The `[llm]` section failed fail-closed validation (e.g.
    /// `provider = "mistral"` without an API key, or
    /// `provider = "openai-compatible"` without `base_url`). Surfaced
    /// at boot from `app::build_app` via `LlmConfig::validate`.
    #[error("invalid llm config: {0}")]
    InvalidLlm(String),
    /// A generic section-level validation failure (e.g. an invalid
    /// slug in `[agents.mcp].servers[]`). The message names the
    /// section and the offending key, never a secret value.
    #[error("invalid config: {0}")]
    Invalid(String),
}
