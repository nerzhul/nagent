//! `config` — the provider-facing LLM configuration types.
//!
//! Moved here from `nagent-server/src/config/llm.rs` in the P1-5
//! `nagent-llm` extraction: every module
//! that speaks the provider wire format (`provider`, `anthropic`,
//! `client`, `context_window`, …) names these types, and `nagent-llm`
//! may not depend on `nagent-server`. The server keeps the config
//! *loading* side (TOML schema + env resolution + validation wiring)
//! and re-exports these types under its own `crate::config` path, so
//! no call site moves.
//!
//! Pure data + defaults only — no I/O, no DB, no env reads.

use std::time::Duration;

/// Authentication mode applied to inbound `/v1/*` requests.
///
/// `Disabled` is a deliberate convenience for trusted local deployments
/// where the bind address is loopback and the operator accepts that
/// anyone on the same host can drive the LLM. `Bearer` requires an
/// `Authorization: Bearer <key>` header on every `/v1/*` request and
/// returns `401 Unauthorized` when the header is missing or the key
/// does not match `api_key`. `Forward` is the historical behaviour:
/// the server only attaches an `Authorization` header on outbound
/// upstream requests (when `api_key` is set) and never inspects the
/// inbound header — equivalent to `Disabled` for the local trust
/// model but documented as a separate value so the operator has to
/// make the choice explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LlmAuthMode {
    /// Require `Authorization: Bearer <key>` on every `/v1/*` request.
    Bearer,
    /// Do not inspect the inbound header. Kept for backwards
    /// compatibility with deployments that already gate the proxy via
    /// a reverse proxy.
    #[default]
    Forward,
    /// Explicit "no auth". Same runtime behaviour as `Forward` but
    /// distinguishes deployments that have deliberately opted out so
    /// `main` can emit a startup warning when the server binds a
    /// non-loopback address.
    Disabled,
}

impl LlmAuthMode {
    /// Parse the human-friendly form (`disabled`, `bearer`, `forward`).
    /// Case-insensitive; unknown values surface as `InvalidEnv` so a
    /// typo in the config never silently reverts to the default.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bearer" => Ok(Self::Bearer),
            "forward" => Ok(Self::Forward),
            "disabled" => Ok(Self::Disabled),
            other => Err(format!(
                "expected one of `bearer`, `forward`, `disabled`, got `{other}`"
            )),
        }
    }
}

impl From<String> for LlmAuthMode {
    /// Conversion used by the TOML path: the TOML file holds the
    /// human-friendly form (`"bearer"`, `"forward"`, `"disabled"`).
    /// Unknown values fall back to [`LlmAuthMode::default`] so a typo
    /// in a config file never prevents the server from booting — the
    /// env-var path is the strict one because the operator is more
    /// likely to spot a startup error than a silently-ignored file
    /// value.
    fn from(s: String) -> Self {
        Self::parse(&s).unwrap_or_default()
    }
}

/// Upstream LLM provider family selected by `[llm].provider`.
///
/// The proxy speaks the OpenAI-compatible `/v1/chat/completions`
/// wire protocol to every variant; the provider only selects
/// (a) the resolution defaults for `base_url` / `default_model` /
/// `api_key` and (b) the request-body adaptation in
/// `crate::provider::adapt_request_body` (Ollama-native
/// `options.*` knobs vs. the generic top-level `max_tokens`).
///
/// `Ollama` is the default so existing deployments keep today's
/// behaviour exactly; `Mistral` targets the hosted Mistral API
/// (`https://api.mistral.ai/v1`, API key required); `OpenAiCompatible`
/// is any other self-hosted OpenAI-compatible server, where the
/// operator must supply `base_url` and `default_model` explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LlmProvider {
    /// Local Ollama (default). Legacy `OLLAMA_*` env names apply.
    #[default]
    Ollama,
    /// Any other OpenAI-compatible upstream (llama.cpp's llama-server,
    /// vLLM, LM Studio, …). No defaults: `base_url` and
    /// `default_model` must be set explicitly (startup error).
    OpenAiCompatible,
    /// Hosted Mistral API (`https://api.mistral.ai/v1`). An outbound
    /// API key is required (startup fails closed without one).
    Mistral,
    /// Hosted Anthropic API (`https://api.anthropic.com`). An outbound
    /// API key is required; the proxy translates the OpenAI-shaped
    /// wire protocol to `/v1/messages`.
    Anthropic,
}

impl LlmProvider {
    /// Parse the human-friendly form (`ollama`, `openai-compatible`,
    /// `mistral`). Case-insensitive; unknown values surface as an
    /// error so a typo in the env var fails at boot instead of
    /// silently reverting to the default.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ollama" => Ok(Self::Ollama),
            "openai-compatible" | "openai_compatible" | "openai" => Ok(Self::OpenAiCompatible),
            "mistral" => Ok(Self::Mistral),
            "anthropic" => Ok(Self::Anthropic),
            other => Err(format!(
                "expected one of `ollama`, `openai-compatible`, `mistral`, `anthropic`, got `{other}`"
            )),
        }
    }

    /// Canonical wire/TOML spelling of the provider.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Mistral => "mistral",
            Self::Anthropic => "anthropic",
        }
    }

    /// Provider-default `base_url` when neither env nor TOML set one.
    /// `None` for `OpenAiCompatible` — the operator must be explicit
    /// there, and `validate()` turns the empty result into a startup
    /// error when the proxy is enabled.
    pub fn default_base_url(&self) -> Option<&'static str> {
        match self {
            Self::Ollama => Some("http://localhost:11434"),
            Self::OpenAiCompatible => None,
            Self::Mistral => Some("https://api.mistral.ai/v1"),
            Self::Anthropic => Some("https://api.anthropic.com"),
        }
    }

    /// Provider-default `default_model` when neither env nor TOML set
    /// one. `None` for `OpenAiCompatible` (see [`Self::default_base_url`]).
    pub fn default_model(&self) -> Option<&'static str> {
        match self {
            Self::Ollama => Some("llama3.1"),
            Self::OpenAiCompatible => None,
            Self::Mistral => Some("mistral-small-latest"),
            Self::Anthropic => Some("claude-sonnet-4-5"),
        }
    }
}

impl From<String> for LlmProvider {
    /// Conversion used by the TOML path — same lenient contract as
    /// [`LlmAuthMode::from`]: an unknown value in a config file falls
    /// back to the default instead of blocking boot; the env-var
    /// path (`LLM_PROVIDER`) is the strict one.
    fn from(s: String) -> Self {
        Self::parse(&s).unwrap_or_default()
    }
}

/// Server-side default reasoning level applied when a chat request
/// carries no `reasoning` field. `Auto`
/// keeps the provider default and sends no knob at all; the other
/// levels are injected as `reasoning: {"level": …}` and then gated by
/// the capability map exactly like a client-supplied choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningDefaultLevel {
    #[default]
    Auto,
    Off,
    Low,
    Medium,
    High,
}

impl ReasoningDefaultLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// One entry of the reasoning-capability map: which model families
/// honour a reasoning level, and which
/// levels they honour. Consulted by
/// `crate::provider::adapt_request_body` for the gated
/// providers; additive on top of the built-in families.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct ReasoningModelCapability {
    /// Case-insensitive model-id patterns. `*` is the only wildcard
    /// (ordered-segment match); a pattern without `*` matches by
    /// prefix.
    pub patterns: Vec<String>,
    /// Reasoning levels honoured for matching models (`low`,
    /// `medium`, `high`). Defaults to all three; an explicit empty
    /// list means "no reasoning support".
    #[serde(default = "default_reasoning_levels")]
    pub levels: Vec<String>,
}

fn default_reasoning_levels() -> Vec<String> {
    ["low", "medium", "high"]
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

///
/// When `enabled` is `false` only the instance-wide `internal`
/// provider is disabled: the `/v1/*` routes stay registered and
/// per-user providers keep working, but requests resolving to
/// `internal` are rejected. Use `[chat].enabled` to turn the chat
/// UI off entirely.
#[derive(Debug, Clone)]
pub struct LlmConfig {
    /// Master switch for the `internal` provider only — the `/v1/*`
    /// proxy routes themselves stay registered either way.
    pub enabled: bool,
    /// Upstream provider family. Selects the resolution defaults for
    /// `base_url` / `default_model` / `api_key` (see
    /// [`LlmProvider::default_base_url`]) and the request-body
    /// adaptation in `crate::provider::adapt_request_body`.
    /// Env var `LLM_PROVIDER` (strict parse), TOML key
    /// `[llm].provider` (lenient). Defaults to `ollama`.
    pub provider: LlmProvider,
    /// Base URL of the upstream OpenAI-compatible server (typically
    /// `http://localhost:11434` for Ollama, `https://api.mistral.ai/v1`
    /// for Mistral). Env var `LLM_BASE_URL`; the legacy
    /// `OLLAMA_BASE_URL` is honoured when `provider = "ollama"`.
    pub base_url: String,
    /// Default model id for `/v1/chat/completions` when the browser
    /// does not specify one.
    pub default_model: String,
    /// Display filter for the models the chat UI offers on the
    /// `internal` provider: raw JSON text, either
    /// `"all"` or a JSON array of model ids. Display filter only —
    /// hidden models stay callable via an explicit `internal/<model>`
    /// full id. Env var `LLM_VISIBLE_MODELS`, TOML key
    /// `[llm].visible_models`. Default `"all"`.
    pub visible_models: String,
    /// Optional bearer token to forward as `Authorization: Bearer …`
    /// on outbound upstream requests. Unrelated to `inbound_auth_key`
    /// below: setting this lets the proxy talk to an authenticated
    /// upstream without making the inbound `/v1/*` surface private.
    pub api_key: Option<String>,
    /// Bearer key required on inbound `/v1/*` requests when
    /// `auth_mode = Bearer`. Has no effect when `auth_mode` is
    /// `Forward` or `Disabled` — the proxy never inspects the
    /// inbound `Authorization` header in those modes.
    pub inbound_auth_key: Option<String>,
    /// How the proxy authenticates inbound `/v1/*` requests. Defaults
    /// to [`LlmAuthMode::Forward`] (historical behaviour: outbound
    /// header forwarding only). See [`LlmAuthMode`] for the full
    /// semantics.
    pub auth_mode: LlmAuthMode,
    /// Per-chunk idle timeout (no bytes for this long → drop the stream).
    pub request_timeout: Duration,
    /// Comma-separated list of origins allowed to call `/v1/*` via
    /// cross-origin requests. Empty (the default) means the proxy is
    /// same-origin only — preflight requests from any other origin are
    /// rejected and the browser will never even attempt the call.
    pub cors_allow_origins: Vec<String>,
    /// Server-default system prompt prepended to every
    /// `/v1/chat/completions` request. The browser-supplied
    /// "Additional instructions" textarea is appended *after* this so
    /// the admin's intent stays authoritative. Env var
    /// `LLM_SYSTEM_PROMPT`, TOML key `[llm].system_prompt`. An empty
    /// or whitespace-only value is treated as unset (no injection),
    /// keeping the proxy a perfect passthrough by default. Note that
    /// the prompt is sent on every round of the tool loop, so very
    /// long custom prompts multiply with the round count and may
    /// exhaust the model's context window.
    pub system_prompt: Option<String>,
    /// Whether the browser is allowed to forward the user's
    /// approximate geolocation to the LLM as part of the request.
    /// The browser still asks for explicit consent on every visit; this
    /// flag is a defence-in-depth kill-switch so operators handling
    /// sensitive deployments can strip the ephemeral `User's
    /// approximate location:` system message before it ever reaches
    /// the upstream model, regardless of what the browser sends. Env
    /// var `LLM_ALLOW_USER_LOCATION`, TOML key
    /// `[llm].allow_user_location`. Defaults to `true` — the user's
    /// consent in the UI is the primary gate.
    pub allow_user_location: bool,
    /// Whether the browser is allowed to forward the user's IANA
    /// timezone to the LLM as part of the request. The browser still
    /// asks for explicit consent in the Advanced drawer; this flag is
    /// a defence-in-depth kill-switch so operators handling sensitive
    /// deployments can strip the ephemeral `The user's local
    /// timezone is` system message before it ever reaches the
    /// upstream model, regardless of what the browser sends. Env var
    /// `LLM_ALLOW_USER_TIMEZONE`, TOML key
    /// `[llm].allow_user_timezone`. Defaults to `true` — the user's
    /// consent in the UI is the primary gate. Independent from
    /// `allow_user_location`: an operator may forbid one without
    /// touching the other.
    pub allow_user_timezone: bool,
    /// Whether the proxy is allowed to inject the per-user reply-
    /// language system message (`USER_REPLY_LANGUAGE_MARKER`) when the
    /// authenticated user has set a non-default reply language in
    /// the Advanced drawer. The kill-switch exists for symmetry with
    /// `allow_user_location` / `allow_user_timezone` so operators
    /// handling sensitive deployments can forbid the language hint
    /// from reaching the upstream model regardless of what the user
    /// picked. Env var `LLM_ALLOW_USER_REPLY_LANGUAGE`, TOML key
    /// `[llm].allow_user_reply_language`. Defaults to `true` — the
    /// user's preference in the UI is the primary gate. Independent
    /// from the other two flags: an operator may forbid one without
    /// touching the others.
    pub allow_user_reply_language: bool,
    /// Whether the proxy is allowed to inject the per-user long-term
    /// memory system message (`USER_MEMORIES_MARKER`) when the
    /// authenticated user has opted in via `memory_enabled`. The
    /// kill-switch exists for symmetry with `allow_user_location` /
    /// `allow_user_timezone` / `allow_user_reply_language` so
    /// operators handling sensitive deployments can forbid the
    /// memory hint from reaching the upstream model regardless of
    /// what the user picked in Settings → Memory. Env var
    /// `LLM_ALLOW_USER_MEMORY`, TOML key
    /// `[llm].allow_user_memory`. Defaults to `true` — the user's
    /// `memory_enabled` opt-in is the primary gate; the auto-prompt
    /// injection is skipped regardless when this flag is `false`.
    /// Independent from the other three flags: an operator may
    /// forbid one without touching the others.
    pub allow_user_memory: bool,
    /// Whether the proxy is allowed to inject the per-user Shortcut
    /// story-language system message (`USER_SHORTCUT_LANGUAGE_MARKER`)
    /// when the authenticated user has saved a non-`auto` `language`
    /// field on the `shortcut` integration (Settings → Integrations →
    /// Shortcut). The block tells the LLM to write
    /// `shortcut_create_story`'s `name` / `description` in that
    /// language even when the chat is in another language. The
    /// kill-switch exists for symmetry with `allow_user_location` /
    /// `allow_user_timezone` / `allow_user_reply_language` /
    /// `allow_user_memory`. Env var `LLM_ALLOW_USER_SHORTCUT_LANGUAGE`,
    /// TOML key `[llm].allow_user_shortcut_language`. Defaults to
    /// `true` — the user's picker in the integrations drawer is the
    /// primary gate. Independent from the other four flags.
    pub allow_user_shortcut_language: bool,
    /// Whether the proxy may inject the per-user skills block
    /// (`USER_SKILLS_MARKER`) and wire the `SkillSource` (plan
    /// 1796053196518 phase 2). Env var `LLM_ALLOW_USER_SKILLS`,
    /// TOML key `[llm].allow_user_skills`. Defaults to `true`.
    /// Independent from the other kill-switches. Consumed by
    /// `build_skill_source` (no injection when `false`) and by
    /// `strip_user_skills_if_disabled` (defensive strip).
    pub allow_user_skills: bool,
    /// Whether users may permanently allow a tool from the approval
    /// card ("Toujours autoriser"). When `false`
    /// the tool loop ignores the persisted `tool_permissions` rows
    /// and the intercept degrades `[APPROVE_PERMANENT:…]` to a
    /// session-only override. Env var
    /// `LLM_ALLOW_PERMANENT_TOOL_PERMISSIONS`, TOML key
    /// `[llm].allow_permanent_tool_permissions`. Defaults to `true`.
    pub allow_permanent_tool_permissions: bool,
    /// Maximum number of tool-call rounds a single user turn may
    /// trigger before the proxy bails out and surfaces an error
    /// bubble. Defends against models that loop on a tool call.
    /// Env var `LLM_MAX_TOOL_ROUNDS`, TOML key
    /// `[llm].llm_max_tool_rounds`. Previously mis-housed on
    /// `AgentConfig`; moved here because it gates the proxy's tool
    /// loop, not the agent registry. Default of `64` covers
    /// deep agent compositions where the model chains many
    /// tool calls in a single turn; lower the cap if a specific
    /// upstream shows runaway behaviour.
    pub llm_max_tool_rounds: u32,
    /// Maximum number of auto-continue rounds the loop appends
    /// when the upstream emits `finish_reason: "length"` while
    /// still in the reasoning phase of a reasoning-capable
    /// model (qwen3.5 with reasoning on, DeepSeek-R1, o1/o3,
    /// …). Each auto-continue is a fresh upstream request that
    /// asks the model to "continue from where you left off and
    /// produce the visible answer now" without re-emitting the
    /// prior reasoning (the chat UI already showed it). The
    /// default of `32` is generous — a single long question
    /// rarely needs more than a handful of truncations on
    /// upstreams with a sane `num_ctx`; raise the cap for
    /// providers with a small fixed context window (e.g.
    /// cloud-hosted models where you cannot bump the upstream).
    /// Set to `0` to disable the heuristic; the loop then
    /// closes the stream on truncation, surfacing the reasoning
    /// text to the user and leaving continuation to an explicit
    /// "continue" prompt. Env var `LLM_MAX_AUTO_CONTINUES`,
    /// TOML key `[llm].llm_max_auto_continues`. See
    /// `docs/llm-configuration.md` for the full contract.
    pub llm_max_auto_continues: u32,
    /// Optional per-response generation cap (in tokens) forwarded
    /// to the upstream as `options.num_predict`. Reasoners
    /// (deepseek-r1, qwen3.5 with thinking on, o1/o3) emit a long
    /// reasoning phase before any tool call; the Ollama default
    /// of `128` tokens cuts them off mid-thought and trips the
    /// `llm_max_auto_continues` heuristic into a loop. Setting
    /// this to `2048` or `4096` lets the model finish a single
    /// reasoning + tool-call round in one upstream request, so the
    /// auto-continue heuristic rarely fires. `None` (the default)
    /// leaves the upstream's `num_predict` untouched — the proxy
    /// only injects the field when the operator opts in.
    /// **Ollama-specific**: the field name comes from Ollama's
    /// native parameters and is forwarded under the
    /// `options.*` slot of the OpenAI-compatible
    /// `/v1/chat/completions` body. Other upstreams (llama.cpp's
    /// llama-server, vLLM, OpenRouter) do not honour this key.
    /// Env var `LLM_OLLAMA_NUM_PREDICT`, TOML key
    /// `[llm].ollama_num_predict`. See
    /// `docs/llm-configuration.md` for the full contract.
    pub ollama_num_predict: Option<u32>,
    /// Optional context-window size forwarded to the upstream as
    /// `options.num_ctx`. Ollama defaults to a 2048-token context
    /// window, which is too small for reasoning models
    /// (deepseek-r1, qwen3.5 with thinking on): they truncate
    /// mid-thought and trip the `llm_max_auto_continues`
    /// heuristic.
    ///
    /// Setting this to `32768` or `65536` lets the model finish
    /// a long reasoning + tool-call round in one upstream
    /// request, so the auto-continue heuristic rarely fires.
    ///
    /// `None` (the default) leaves the upstream's `num_ctx`
    /// untouched — the proxy only injects the field when the
    /// operator opts in, so a deployment that already pins
    /// `num_ctx` via the Modelfile or `OLLAMA_CONTEXT_LENGTH`
    /// keeps working without modification.
    ///
    /// **Ollama-specific**: the field name comes from Ollama's
    /// native parameters and is forwarded under the
    /// `options.*` slot of the OpenAI-compatible
    /// `/v1/chat/completions` body. Other upstreams (llama.cpp's
    /// llama-server, vLLM, OpenRouter) do not honour this key.
    /// Env var `LLM_OLLAMA_NUM_CTX`, TOML key
    /// `[llm].ollama_num_ctx`. See
    /// `docs/llm-configuration.md` for the full contract.
    pub ollama_num_ctx: Option<u32>,
    /// Optional generic per-response generation cap (in tokens)
    /// forwarded to the upstream as the top-level `max_tokens` field
    /// of the `/v1/chat/completions` body — the spelling every
    /// non-Ollama OpenAI-compatible API (Mistral, OpenAI, vLLM, …)
    /// honours. On `provider = "ollama"` this knob is ignored in favour
    /// of `ollama_num_predict`; on every other provider
    /// `ollama_num_predict` is honoured *as* `max_tokens` when
    /// `max_tokens` itself is unset, so one knob covers both families —
    /// the generic `max_tokens` wins when both are set. Env var
    /// `LLM_MAX_TOKENS`, TOML key `[llm].max_tokens`. `None` (the
    /// default) leaves the upstream's own cap untouched.
    pub max_tokens: Option<u32>,
    /// Optional path of the tool-call debug log (JSONL, one event per
    /// line). When set, the LLM proxy appends every tool-loop event
    /// (rounds, per-round `tools=[]`, `search_tools` queries and hits,
    /// dispatches, results, guard trips) to this file — see
    /// `docs/architecture/tool-loading.md` §10. Enabled **iff** this
    /// is `Some`; there is no separate boolean flag. Parent
    /// directories are created, the file is opened append-only with
    /// mode `0600` (unix). The file may contain user message content
    /// (credential-looking keys are redacted) — treat it as sensitive
    /// and local-only. Env var `LLM_TOOL_DEBUG_LOG_PATH`, TOML key
    /// `[llm].tool_debug_log_path`. Default `None` = off.
    pub tool_debug_log_path: Option<String>,
    /// Per-string-field truncation cap (bytes) applied to logged
    /// arguments / payloads / message text before they hit the debug
    /// log. Env var `LLM_TOOL_DEBUG_MAX_FIELD_BYTES`, TOML key
    /// `[llm].tool_debug_max_field_bytes`. Default `4096`, clamped to
    /// `256..=1048576`. Only meaningful when `tool_debug_log_path` is
    /// set.
    pub tool_debug_max_field_bytes: u32,
    /// Whether the chat header shows the context-usage pill fed by the
    /// `context_usage` SSE event. Env var `LLM_CONTEXT_USAGE_IN_UI`,
    /// TOML key `[llm].context_usage_in_ui`. Defaults to `true`; the
    /// tool loop simply stops emitting the event when `false`, so the
    /// pill never renders.
    pub context_usage_in_ui: bool,
    /// Whether the tool loop compacts older history into a summary once
    /// a round reaches `auto_compact_threshold_pct` of the context
    /// window (proactive), and on a `context_length_exceeded` 400
    /// (reactive). Env var `LLM_AUTO_COMPACT`, TOML key
    /// `[llm].auto_compact`. Defaults to `true`.
    pub auto_compact: bool,
    /// Fill ratio, in percent of the context window, that triggers a
    /// proactive compaction. Env var
    /// `LLM_AUTO_COMPACT_THRESHOLD_PCT`, TOML key
    /// `[llm].auto_compact_threshold_pct`. Defaults to `70`, clamped to
    /// `1..=100`.
    pub auto_compact_threshold_pct: u32,
    /// Token cap for the summary produced by a compaction call. Env var
    /// `LLM_COMPACT_SUMMARY_MAX_TOKENS`, TOML key
    /// `[llm].compact_summary_max_tokens`. Defaults to `2048`.
    pub compact_summary_max_tokens: u32,
    /// Per-model context-window sizes, keyed by exact model id or by
    /// prefix (`qwen3.5:35b` matches `internal/qwen3.5:35b`). Consulted
    /// before any upstream probe. Env var
    /// `LLM_MODEL_CONTEXT_LENGTHS` (a JSON object), TOML table
    /// `[llm.model_context_lengths]`. Empty by default.
    pub model_context_lengths: std::collections::BTreeMap<String, u64>,
    /// Reasoning-capability map: model-id
    /// patterns and the reasoning levels they honour, consulted for
    /// the gated providers (OpenAI-compatible `reasoning_effort`,
    /// Anthropic `thinking`). Additive on top of the built-in
    /// families. Env var `LLM_REASONING_MODELS` (a JSON array), TOML
    /// key `[llm].reasoning_models`; env wins wholesale when set.
    /// Empty by default.
    pub reasoning_models: Vec<ReasoningModelCapability>,
    /// Server-side default reasoning level for chat requests that
    /// carry no `reasoning` field. Env var
    /// `LLM_REASONING_DEFAULT`, TOML key `[llm].reasoning_default`.
    /// Defaults to `auto` (provider default, no knob sent).
    pub reasoning_default: ReasoningDefaultLevel,
    /// Number of most-recent conversation units kept verbatim when the
    /// history is shrunk or compacted. Env var
    /// `LLM_CONTEXT_KEEP_LAST_MESSAGES`, TOML key
    /// `[llm].context_keep_last_messages`. Defaults to `8`, clamped to
    /// `2..=64`.
    pub context_keep_last_messages: u32,
    /// Compact/shrink recovery attempts allowed after a
    /// `context_length_exceeded` 400 before the typed error is sent.
    /// Env var `LLM_MAX_CONTEXT_RETRIES`, TOML key
    /// `[llm].max_context_retries`. Defaults to `2`, clamped to
    /// `0..=5`.
    pub max_context_retries: u32,
    /// Maximum number of history compactions the tool loop performs per
    /// turn (proactive + reactive combined). Env var
    /// `LLM_MAX_COMPACTIONS_PER_TURN`, TOML key
    /// `[llm].max_compactions_per_turn`. Defaults to `3`, clamped to
    /// `1..=10`.
    pub max_compactions_per_turn: u32,
    /// Maximum retry attempts at round open on retryable upstream
    /// errors (5xx, 429, connection-level failures) before any token
    /// is streamed. Mid-stream failures still fail the round. Env var
    /// `LLM_MAX_RETRIES`, TOML key `[llm].max_retries`. Defaults to
    /// `2`, clamped to `0..=5`.
    pub max_retries: u32,
    /// Base backoff between round-open retries in milliseconds;
    /// doubles each attempt (exponential backoff). Env var
    /// `LLM_RETRY_BACKOFF_MS`, TOML key `[llm].retry_backoff_ms`.
    /// Defaults to `500`, clamped to `100..=10000`.
    pub retry_backoff_ms: u64,
    /// Whether a tool result larger than `tool_prompt_max_chars` is
    /// replaced, in the messages sent to the model, by a short summary
    /// (tool name, size, error lines / tail) while the full payload
    /// still streams to the UI over SSE. Env var
    /// `LLM_TOOL_PROMPT_SUMMARIZE`, TOML key
    /// `[llm].tool_prompt_summarize`. Defaults to `true`.
    pub tool_prompt_summarize: bool,
    /// Char cap above which a tool result is summarized for the model
    /// (see `tool_prompt_summarize`). Env var
    /// `LLM_TOOL_PROMPT_MAX_CHARS`, TOML key
    /// `[llm].tool_prompt_max_chars`. Defaults to `8000`, clamped to
    /// `256..=1048576`.
    pub tool_prompt_max_chars: u32,
    /// Fill ratio (percent of the context window) at which the
    /// `context_usage` SSE event carries `suggest_compact: true` so the
    /// UI can offer a one-click compaction. Env var
    /// `LLM_CONTEXT_WARN_PCT`, TOML key `[llm].context_warn_pct`.
    /// Defaults to `80`, clamped to `1..=100`.
    pub context_warn_pct: u32,
    /// Default model for `task_spawn` subtasks when neither the tool
    /// argument nor the user's Settings preference picks one. A
    /// `provider/model` full id or a bare model id (the `internal`
    /// provider). Env var `LLM_SUBTASK_MODEL`, TOML key
    /// `[llm].subtask_model`. `None` (the default) means subtasks
    /// inherit the parent turn's model.
    pub subtask_model: Option<String>,
    /// Hard rail on the models a subtask may run on: glob patterns
    /// matched against the `provider/model` full id (case-insensitive,
    /// `*` wildcard, prefix match without `*`). Gates the tool
    /// argument and the per-user preference; the operator's own
    /// `subtask_model` default is exempt. Env var
    /// `LLM_SUBTASK_MODELS_ALLOWLIST` (comma-separated), TOML key
    /// `[llm].subtask_models_allowlist`. Empty (the default) means no
    /// rail.
    pub subtask_models_allowlist: Vec<String>,
    /// Directory with additional `.md` system-prompt presets, listed
    /// by `GET /api/prompt-presets` and merged with the embedded
    /// presets shipped under `src/static/prompts/`. Operator-
    /// extensible without a rebuild. Env var `LLM_PROMPT_PRESETS_DIR`,
    /// TOML key `[llm].prompt_presets_dir`. `None` (the default) means
    /// only the embedded presets are offered.
    pub prompt_presets_dir: Option<String>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: LlmProvider::default(),
            base_url: "http://localhost:11434".to_string(),
            default_model: "llama3.1".to_string(),
            visible_models: "\"all\"".to_string(),
            api_key: None,
            inbound_auth_key: None,
            auth_mode: LlmAuthMode::default(),
            request_timeout: Duration::from_secs(120),
            cors_allow_origins: Vec::new(),
            system_prompt: None,
            allow_user_location: true,
            allow_user_timezone: true,
            allow_user_reply_language: true,
            allow_user_memory: true,
            allow_user_shortcut_language: true,
            allow_user_skills: true,
            allow_permanent_tool_permissions: true,
            llm_max_tool_rounds: 64,
            llm_max_auto_continues: 32,
            ollama_num_predict: None,
            ollama_num_ctx: None,
            max_tokens: None,
            tool_debug_log_path: None,
            tool_debug_max_field_bytes: 4096,
            context_usage_in_ui: true,
            auto_compact: true,
            auto_compact_threshold_pct: 70,
            compact_summary_max_tokens: 2048,
            model_context_lengths: std::collections::BTreeMap::new(),
            reasoning_models: Vec::new(),
            reasoning_default: ReasoningDefaultLevel::default(),
            context_keep_last_messages: 8,
            max_context_retries: 2,
            max_compactions_per_turn: 3,
            max_retries: 2,
            retry_backoff_ms: 500,
            tool_prompt_summarize: true,
            tool_prompt_max_chars: 8000,
            context_warn_pct: 80,
            subtask_model: None,
            subtask_models_allowlist: Vec::new(),
            prompt_presets_dir: None,
        }
    }
}
