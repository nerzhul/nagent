//! `voice.toml` parsing for `nagent-voice-service` (plan
//! 1791998742957).
//!
//! The voice service is stateless (no DB), so its config is a single
//! TOML file whose shape mirrors
//! `docs/examples/voice-service.toml.example`:
//!
//! ```toml
//! bind_addr = "0.0.0.0:8081"
//! [auth]
//! shared_secret = "…"          # same value as nagent-server [voice.external].shared_secret
//! token_audience = "nagent-voice"
//! expected_issuer = "nagent-server"
//! leeway_seconds = 30
//! allowed_origins = ["http://localhost:8080"]
//! [stt]
//! enabled = true
//! whisper_model_path = "/models/ggml-base.bin"
//! [tts]
//! enabled = false
//! …
//! [server.limits]
//! …
//! [server.rate_limits]
//! stt_per_min = 120
//! ```
//!
//! The heavy knob types (`[stt]`, `[tts]`, `[server.limits]`,
//! `[server.rate_limits]`) intentionally mirror the main server's
//! sections so an operator can move their existing `[stt]` / `[tts]`
//! blocks into `voice.toml` verbatim. Every section also accepts a
//! `VOICE_*` env override (see [`load`]) so container / k8s
//! deployments can drive the service from a ConfigMap + Secret
//! without mounting a file.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceServiceConfig {
    /// `VOICE_BIND_ADDR` wins.
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    #[serde(default)]
    pub auth: AuthSection,
    #[serde(default)]
    pub stt: SttSection,
    #[serde(default)]
    pub tts: TtsSection,
    #[serde(default)]
    pub server: ServerSection,
}

fn default_bind_addr() -> String {
    "0.0.0.0:8081".to_string()
}

/// `[auth]` — JWT verification + CORS allowlist. `Debug` is manual
/// so the shared secret is never printed (AGENTS.md §6).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSection {
    /// HMAC-SHA256 shared secret, identical to the main server's
    /// `[voice.external].shared_secret`. Required — the service
    /// refuses to boot without it. Never logged (AGENTS.md §6); the
    /// `Debug` impl below redacts it.
    pub shared_secret: Option<String>,
    #[serde(default = "default_token_audience")]
    pub token_audience: String,
    #[serde(default = "default_issuer")]
    pub expected_issuer: String,
    #[serde(default = "default_leeway")]
    pub leeway_seconds: u64,
    /// CORS allowlist for browser calls (`Origin` values). Also used
    /// for the WS upgrade's `Origin` check. Empty = no browser
    /// origin is accepted (fail-closed); non-browser clients that
    /// send no `Origin` header are unaffected.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
}

fn default_token_audience() -> String {
    "nagent-voice".to_string()
}
fn default_issuer() -> String {
    "nagent-server".to_string()
}
fn default_leeway() -> u64 {
    30
}

impl Default for AuthSection {
    fn default() -> Self {
        Self {
            shared_secret: None,
            token_audience: default_token_audience(),
            expected_issuer: default_issuer(),
            leeway_seconds: default_leeway(),
            allowed_origins: Vec::new(),
        }
    }
}

impl AuthSection {
    /// Redact the secret in Debug output (AGENTS.md §6).
    fn fmt_redacted(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthSection")
            .field(
                "shared_secret",
                &self.shared_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("token_audience", &self.token_audience)
            .field("expected_issuer", &self.expected_issuer)
            .field("leeway_seconds", &self.leeway_seconds)
            .field("allowed_origins", &self.allowed_origins)
            .finish()
    }
}

impl std::fmt::Debug for AuthSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fmt_redacted(f)
    }
}

/// Which STT backend runs. The real whisper-rs backend is always
/// compiled in (no cargo feature anymore); `mock`
/// exists for tests and smoke runs without a model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SttBackendKind {
    #[default]
    Whisper,
    Mock,
}

impl std::str::FromStr for SttBackendKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "whisper" => Ok(Self::Whisper),
            "mock" => Ok(Self::Mock),
            other => Err(format!(
                "unknown STT backend {other:?} (expected whisper|mock)"
            )),
        }
    }
}

/// `[stt]` — mirrors the main server's section.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SttSection {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub backend: SttBackendKind,
    #[serde(default = "default_model_path")]
    pub whisper_model_path: String,
}

fn default_true() -> bool {
    true
}
fn default_model_path() -> String {
    "/models/ggml-base.bin".to_string()
}

impl Default for SttSection {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            backend: SttBackendKind::default(),
            whisper_model_path: default_model_path(),
        }
    }
}

/// `[tts]` — mirrors the main server's section; projects onto
/// `nagent_tts::TtsSettings`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsSection {
    #[serde(default)]
    pub enabled: bool,
    /// Engine: `"piper"` (default) or `"kokoro"` (plan 1797500000003).
    /// Kokoro also requires the `nagent-tts/kokoro` cargo feature at
    /// build time; when the feature is off, boot warns and the
    /// `/v1/audio/*` routes stay unregistered.
    #[serde(default = "default_engine")]
    pub engine: String,
    #[serde(default = "default_tts_model_dir")]
    pub model_dir: String,
    #[serde(default = "default_voice_en")]
    pub voice_en: String,
    #[serde(default = "default_voice_fr")]
    pub voice_fr: String,
    #[serde(default = "default_lang")]
    pub default_lang: String,
    #[serde(default = "default_length_scale")]
    pub length_scale: f32,
    #[serde(default = "default_noise_scale")]
    pub noise_scale: f32,
    #[serde(default = "default_noise_w")]
    pub noise_w: f32,
    #[serde(default = "default_max_input_chars")]
    pub max_input_chars: usize,
    #[serde(default = "default_synth_concurrency")]
    pub synth_concurrency: usize,
    #[serde(default)]
    pub synth_max_queue: usize,
    #[serde(default)]
    pub synth_queue_timeout_ms: u64,
}

fn default_engine() -> String {
    "piper".to_string()
}
fn default_tts_model_dir() -> String {
    "/models/piper".to_string()
}
fn default_voice_en() -> String {
    "en_US-lessac-medium".to_string()
}
fn default_voice_fr() -> String {
    "fr_FR-upmc-medium".to_string()
}
/// Engine-aware default voice ids (plan 1797500000003 step 7): when
/// the engine is Kokoro and the operator left the voice at the Piper
/// default, project onto the highest-graded Kokoro voices instead —
/// `af_heart` (EN, grade A) and `ff_siwis` (the only FR voice,
/// grade B/B−). An explicitly configured voice is always kept as-is,
/// and Piper deployments never see a behaviour change.
fn kokoro_default_voice_en() -> String {
    "af_heart".to_string()
}
fn kokoro_default_voice_fr() -> String {
    "ff_siwis".to_string()
}
fn default_lang() -> String {
    "en".to_string()
}
fn default_length_scale() -> f32 {
    1.0
}
fn default_noise_scale() -> f32 {
    0.667
}
fn default_noise_w() -> f32 {
    0.8
}
fn default_max_input_chars() -> usize {
    2_000
}
fn default_synth_concurrency() -> usize {
    1
}

impl Default for TtsSection {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: default_engine(),
            model_dir: default_tts_model_dir(),
            voice_en: default_voice_en(),
            voice_fr: default_voice_fr(),
            default_lang: default_lang(),
            length_scale: default_length_scale(),
            noise_scale: default_noise_scale(),
            noise_w: default_noise_w(),
            max_input_chars: default_max_input_chars(),
            synth_concurrency: default_synth_concurrency(),
            synth_max_queue: 0,
            synth_queue_timeout_ms: 0,
        }
    }
}

impl From<&TtsSection> for nagent_tts::TtsSettings {
    fn from(t: &TtsSection) -> Self {
        // Engine-aware voice defaults: switching `engine` to kokoro
        // without touching the voice ids projects the Piper defaults
        // onto the Kokoro equivalents (see `kokoro_default_voice_*`).
        let kokoro = t.engine == "kokoro";
        let voice_en = if kokoro && t.voice_en == default_voice_en() {
            kokoro_default_voice_en()
        } else {
            t.voice_en.clone()
        };
        let voice_fr = if kokoro && t.voice_fr == default_voice_fr() {
            kokoro_default_voice_fr()
        } else {
            t.voice_fr.clone()
        };
        Self {
            enabled: t.enabled,
            engine: t.engine.clone(),
            model_dir: PathBuf::from(&t.model_dir),
            voice_en,
            voice_fr,
            default_lang: t.default_lang.clone(),
            max_input_chars: t.max_input_chars,
            synth_concurrency: t.synth_concurrency,
            synth_max_queue: t.synth_max_queue,
            synth_queue_timeout_ms: t.synth_queue_timeout_ms,
        }
    }
}

/// `[server]` — transport guardrails for the voice service.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    #[serde(default)]
    pub limits: LimitsSection,
    #[serde(default)]
    pub rate_limits: RateLimitsSection,
}

/// `[server.limits]` — inbound WS frame limits + WS concurrency caps.
/// Mirrors the main server's `LimitsConfig` fields the WS path uses.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsSection {
    #[serde(default = "default_max_audio_frame_samples")]
    pub max_audio_frame_samples: usize,
    #[serde(default = "default_required_sample_rate")]
    pub required_sample_rate: u32,
    #[serde(default = "default_max_language_hint_bytes")]
    pub max_language_hint_bytes: usize,
    #[serde(default = "default_ws_max_concurrent")]
    pub ws_max_concurrent: usize,
    #[serde(default = "default_ws_max_per_ip")]
    pub ws_max_per_ip: usize,
}

fn default_max_audio_frame_samples() -> usize {
    30 * 16_000
}
fn default_required_sample_rate() -> u32 {
    16_000
}
fn default_max_language_hint_bytes() -> usize {
    16
}
fn default_ws_max_concurrent() -> usize {
    1024
}
fn default_ws_max_per_ip() -> usize {
    16
}

impl Default for LimitsSection {
    fn default() -> Self {
        Self {
            max_audio_frame_samples: default_max_audio_frame_samples(),
            required_sample_rate: default_required_sample_rate(),
            max_language_hint_bytes: default_max_language_hint_bytes(),
            ws_max_concurrent: default_ws_max_concurrent(),
            ws_max_per_ip: default_ws_max_per_ip(),
        }
    }
}

/// `[server.rate_limits]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitsSection {
    #[serde(default = "default_stt_per_min")]
    pub stt_per_min: u32,
}

fn default_stt_per_min() -> u32 {
    120
}

impl Default for RateLimitsSection {
    fn default() -> Self {
        Self {
            stt_per_min: default_stt_per_min(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read voice-service config {0}: {1}")]
    Read(String, String),
    #[error("cannot parse voice-service config {0}: {1}")]
    Parse(String, String),
    #[error(
        "[auth].shared_secret is required (generate one with `openssl rand -hex 32` and set the SAME value in nagent-server [voice.external].shared_secret); env override: VOICE_AUTH_SHARED_SECRET"
    )]
    MissingSharedSecret,
    #[error("[auth].shared_secret must be at least 32 characters")]
    WeakSharedSecret,
    #[error("invalid VOICE_BIND_ADDR: {0}")]
    InvalidBindAddr(String),
}

fn env_opt(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// Load the config: `--config PATH` > `VOICE_SERVICE_CONFIG` env >
/// `/etc/nagent/voice.toml` > `./voice.toml` (when present) >
/// defaults. `VOICE_*` env vars override individual TOML keys.
pub fn load(path: Option<&Path>) -> Result<VoiceServiceConfig, ConfigError> {
    let _ = dotenvy::dotenv();
    let path = path
        .map(|p| p.to_path_buf())
        .or_else(|| env_opt("VOICE_SERVICE_CONFIG").map(PathBuf::from))
        .or_else(|| {
            let p = PathBuf::from("/etc/nagent/voice.toml");
            p.exists().then_some(p)
        })
        .or_else(|| {
            let p = PathBuf::from("voice.toml");
            p.exists().then_some(p)
        });
    let mut cfg: VoiceServiceConfig = match path.as_ref() {
        Some(p) => {
            let text = std::fs::read_to_string(p)
                .map_err(|e| ConfigError::Read(p.display().to_string(), e.to_string()))?;
            toml::from_str(&text)
                .map_err(|e| ConfigError::Parse(p.display().to_string(), e.to_string()))?
        }
        None => toml::from_str("")
            .map_err(|e| ConfigError::Parse("<defaults>".into(), e.to_string()))?,
    };
    apply_env_overrides(&mut cfg);
    validate(&cfg)?;
    Ok(cfg)
}

fn apply_env_overrides(cfg: &mut VoiceServiceConfig) {
    if let Some(v) = env_opt("VOICE_BIND_ADDR") {
        cfg.bind_addr = v;
    }
    if let Some(v) = env_opt("VOICE_AUTH_SHARED_SECRET") {
        cfg.auth.shared_secret = Some(v);
    }
    if let Some(v) = env_opt("VOICE_AUTH_TOKEN_AUDIENCE") {
        cfg.auth.token_audience = v;
    }
    if let Some(v) = env_opt("VOICE_AUTH_EXPECTED_ISSUER") {
        cfg.auth.expected_issuer = v;
    }
    if let Some(v) = env_opt("VOICE_AUTH_LEEWAY_SECONDS")
        && let Ok(n) = v.parse()
    {
        cfg.auth.leeway_seconds = n;
    }
    if let Some(v) = env_opt("VOICE_AUTH_ALLOWED_ORIGINS") {
        cfg.auth.allowed_origins = v
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Some(v) = env_opt("VOICE_STT_ENABLED")
        && let Ok(b) = v.parse()
    {
        cfg.stt.enabled = b;
    }
    if let Some(v) = env_opt("VOICE_STT_BACKEND")
        && let Ok(b) = v.parse()
    {
        cfg.stt.backend = b;
    }
    if let Some(v) = env_opt("VOICE_STT_WHISPER_MODEL_PATH") {
        cfg.stt.whisper_model_path = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_ENABLED")
        && let Ok(b) = v.parse()
    {
        cfg.tts.enabled = b;
    }
    if let Some(v) = env_opt("VOICE_TTS_ENGINE") {
        cfg.tts.engine = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_MODEL_DIR") {
        cfg.tts.model_dir = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_VOICE_EN") {
        cfg.tts.voice_en = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_VOICE_FR") {
        cfg.tts.voice_fr = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_DEFAULT_LANG") {
        cfg.tts.default_lang = v;
    }
    if let Some(v) = env_opt("VOICE_TTS_LENGTH_SCALE")
        && let Ok(n) = v.parse()
    {
        cfg.tts.length_scale = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_NOISE_SCALE")
        && let Ok(n) = v.parse()
    {
        cfg.tts.noise_scale = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_NOISE_W")
        && let Ok(n) = v.parse()
    {
        cfg.tts.noise_w = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_MAX_INPUT_CHARS")
        && let Ok(n) = v.parse()
    {
        cfg.tts.max_input_chars = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_SYNTH_CONCURRENCY")
        && let Ok(n) = v.parse()
    {
        cfg.tts.synth_concurrency = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_SYNTH_MAX_QUEUE")
        && let Ok(n) = v.parse()
    {
        cfg.tts.synth_max_queue = n;
    }
    if let Some(v) = env_opt("VOICE_TTS_SYNTH_QUEUE_TIMEOUT_MS")
        && let Ok(n) = v.parse()
    {
        cfg.tts.synth_queue_timeout_ms = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_LIMITS_MAX_AUDIO_FRAME_SAMPLES")
        && let Ok(n) = v.parse()
    {
        cfg.server.limits.max_audio_frame_samples = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_LIMITS_REQUIRED_SAMPLE_RATE")
        && let Ok(n) = v.parse()
    {
        cfg.server.limits.required_sample_rate = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_LIMITS_MAX_LANGUAGE_HINT_BYTES")
        && let Ok(n) = v.parse()
    {
        cfg.server.limits.max_language_hint_bytes = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_LIMITS_WS_MAX_CONCURRENT")
        && let Ok(n) = v.parse()
    {
        cfg.server.limits.ws_max_concurrent = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_LIMITS_WS_MAX_PER_IP")
        && let Ok(n) = v.parse()
    {
        cfg.server.limits.ws_max_per_ip = n;
    }
    if let Some(v) = env_opt("VOICE_SERVER_RATE_LIMITS_STT_PER_MIN")
        && let Ok(n) = v.parse()
    {
        cfg.server.rate_limits.stt_per_min = n;
    }
}

fn validate(cfg: &VoiceServiceConfig) -> Result<(), ConfigError> {
    let Some(secret) = cfg.auth.shared_secret.as_ref() else {
        return Err(ConfigError::MissingSharedSecret);
    };
    if secret.len() < 32 {
        return Err(ConfigError::WeakSharedSecret);
    }
    cfg.bind_addr
        .parse::<std::net::SocketAddr>()
        .map_err(|e| ConfigError::InvalidBindAddr(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_file_shape_parses() {
        let text = r#"
            bind_addr = "0.0.0.0:8081"
            [auth]
            shared_secret = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            token_audience = "nagent-voice"
            expected_issuer = "nagent-server"
            leeway_seconds = 30
            allowed_origins = ["http://localhost:8080"]
            [stt]
            enabled = true
            whisper_model_path = "/models/ggml-base.en.bin"
            [tts]
            enabled = false
            model_dir = "/models/piper"
            [server.limits]
            max_audio_frame_samples = 480000
            required_sample_rate = 16000
            max_language_hint_bytes = 16
            ws_max_concurrent = 1024
            ws_max_per_ip = 16
            [server.rate_limits]
            stt_per_min = 120
        "#;
        let cfg: VoiceServiceConfig = toml::from_str(text).unwrap();
        assert_eq!(cfg.bind_addr, "0.0.0.0:8081");
        assert_eq!(cfg.auth.token_audience, "nagent-voice");
        assert_eq!(cfg.server.rate_limits.stt_per_min, 120);
        assert!(cfg.stt.enabled);
        assert!(!cfg.tts.enabled);
        validate(&cfg).unwrap();
    }

    #[test]
    fn defaults_are_sane() {
        let cfg: VoiceServiceConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.bind_addr, "0.0.0.0:8081");
        assert_eq!(cfg.auth.leeway_seconds, 30);
        assert!(cfg.stt.enabled);
        assert_eq!(cfg.server.limits.required_sample_rate, 16_000);
        assert!(matches!(
            validate(&cfg),
            Err(ConfigError::MissingSharedSecret)
        ));
    }

    #[test]
    fn weak_secret_rejected() {
        let mut cfg: VoiceServiceConfig = toml::from_str("").unwrap();
        cfg.auth.shared_secret = Some("short".into());
        assert!(matches!(validate(&cfg), Err(ConfigError::WeakSharedSecret)));
    }

    #[test]
    fn debug_redacts_secret() {
        let mut cfg: VoiceServiceConfig = toml::from_str("").unwrap();
        cfg.auth.shared_secret = Some("supersecret-supersecret-supersecret-00".into());
        let dbg = format!("{:?}", cfg.auth);
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("supersecret"));
    }
}
