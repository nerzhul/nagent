//! `voice.external` — `[voice.external]` section: how `nagent-server`
//! reaches the standalone `nagent-voice-service` and mints the HMAC
//! JWT the browser uses to authenticate against it
//! (plan 1791998742957). There is no embedded voice mode anymore: this
//! binary never compiles STT/TTS code, so the section is REQUIRED —
//! a missing/empty section is a boot error (fail-closed: without a
//! shared secret the server would mint unverifiable tokens).
//!
//! The `shared_secret` is a credential: it is never logged, never
//! serialized into a response, and its `Debug` impl prints
//! `<redacted>` (AGENTS.md §6 — the `Config` Debug impl is reachable
//! through `AppState`'s Debug, so the redaction has to live here).

use crate::config::file::TomlVoiceExternalConfig;
use crate::config::{ConfigError, env_opt, resolve_opt_primitive, resolve_opt_string};

/// Minimum accepted length for `shared_secret`, in bytes of the
/// encoded string. `openssl rand -hex 32` produces 64 chars; we accept
/// anything at or above 32 chars so a raw 32-byte base64 value also
/// passes. Shorter values are rejected at boot — a weak HMAC key is
/// worse than no key.
pub const MIN_SHARED_SECRET_LEN: usize = 32;

/// Resolved `[voice.external]` section.
#[derive(Clone)]
pub struct VoiceExternalConfig {
    /// Base URL of the voice service (`http://host:port`).
    pub url: String,
    /// WebSocket URL handed to the browser (`…/ws`). Derived from
    /// `url` when not set explicitly.
    pub ws_url: String,
    /// HTTP base URL handed to the browser. Derived from `url` when
    /// not set explicitly.
    pub http_url: String,
    /// HMAC-SHA256 shared secret (hex or base64, ≥ 32 chars).
    pub shared_secret: String,
    /// JWT `aud` claim. Defaults to `nagent-voice`.
    pub token_audience: String,
    /// JWT lifetime in seconds. Defaults to 86400 (24 h).
    pub token_ttl_seconds: u64,
    /// JWT `iss` claim. Defaults to `nagent-server`.
    pub issuer: String,
}

// Manual Debug: never print the shared secret (AGENTS.md §6). The
// derive would leak it through `Config`'s Debug → `AppState` Debug.
impl std::fmt::Debug for VoiceExternalConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceExternalConfig")
            .field("url", &self.url)
            .field("ws_url", &self.ws_url)
            .field("http_url", &self.http_url)
            .field("shared_secret", &"<redacted>")
            .field("token_audience", &self.token_audience)
            .field("token_ttl_seconds", &self.token_ttl_seconds)
            .field("issuer", &self.issuer)
            .finish()
    }
}

/// Top-level `[voice]` section.
#[derive(Debug, Clone, Default)]
pub struct VoiceConfig {
    pub external: Option<VoiceExternalConfig>,
}

impl VoiceConfig {
    pub fn from_env_with_toml(toml: Option<&TomlVoiceExternalConfig>) -> Result<Self, ConfigError> {
        let Some(toml) = toml else {
            // Env-only path: the section counts as present iff at
            // least one VOICE_EXTERNAL_* env var is set.
            let any_env = [
                "VOICE_EXTERNAL_URL",
                "VOICE_EXTERNAL_WS_URL",
                "VOICE_EXTERNAL_HTTP_URL",
                "VOICE_EXTERNAL_SHARED_SECRET",
            ]
            .iter()
            .any(|k| env_opt(k).is_some());
            if !any_env {
                return Ok(Self { external: None });
            }
            return Self::from_env_with_toml(Some(&TomlVoiceExternalConfig::default()));
        };
        let toml = toml.clone();
        let url = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_URL").as_deref(),
            toml.url.as_deref(),
        )
        .ok_or_else(|| {
            ConfigError::Invalid(
                "[voice.external].url (or VOICE_EXTERNAL_URL) is required when the \
                     [voice.external] section is present"
                    .into(),
            )
        })?;
        let http_url = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_HTTP_URL").as_deref(),
            toml.http_url.as_deref(),
        )
        .unwrap_or_else(|| url.clone());
        let ws_url = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_WS_URL").as_deref(),
            toml.ws_url.as_deref(),
        )
        .unwrap_or_else(|| derive_ws_url(&url));
        let shared_secret = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_SHARED_SECRET").as_deref(),
            toml.shared_secret.as_deref(),
        )
        .ok_or_else(|| {
            ConfigError::Invalid(
                "[voice.external].shared_secret (or VOICE_EXTERNAL_SHARED_SECRET) is \
                 required when the [voice.external] section is present"
                    .into(),
            )
        })?;
        let token_audience = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_TOKEN_AUDIENCE").as_deref(),
            toml.token_audience.as_deref(),
        )
        .unwrap_or_else(|| "nagent-voice".to_string());
        let token_ttl_seconds = resolve_opt_primitive(
            env_opt("VOICE_EXTERNAL_TOKEN_TTL_SECONDS").as_deref(),
            toml.token_ttl_seconds,
            "VOICE_EXTERNAL_TOKEN_TTL_SECONDS",
        )?
        .unwrap_or(86_400);
        let issuer = resolve_opt_string(
            env_opt("VOICE_EXTERNAL_ISSUER").as_deref(),
            toml.issuer.as_deref(),
        )
        .unwrap_or_else(|| "nagent-server".to_string());
        Ok(Self {
            external: Some(VoiceExternalConfig {
                url,
                ws_url,
                http_url,
                shared_secret,
                token_audience,
                token_ttl_seconds,
                issuer,
            }),
        })
    }

    /// Fail-closed validation: `[voice.external]` must be present and
    /// carry a strong enough secret. Called from the server boot path
    /// (`main.rs`) — the voice pipeline is always external, so the
    /// section is mandatory.
    pub fn validate(&self) -> Result<(), ConfigError> {
        match self.external.as_ref() {
            None => Err(ConfigError::Invalid(
                "[voice.external] is required: nagent-server serves no voice route itself, \
                 STT/TTS run in the external nagent-voice-service. Set [voice.external] \
                 (url + shared_secret, env: VOICE_EXTERNAL_URL / \
                 VOICE_EXTERNAL_SHARED_SECRET) — boot refuses to continue without it"
                    .into(),
            )),
            Some(ext) => {
                if ext.shared_secret.len() < MIN_SHARED_SECRET_LEN {
                    return Err(ConfigError::Invalid(format!(
                        "[voice.external].shared_secret must be at least \
                         {MIN_SHARED_SECRET_LEN} characters (generate one with \
                         `openssl rand -hex 32`)"
                    )));
                }
                Ok(())
            }
        }
    }
}

/// Derive the WebSocket URL from the base URL: `http:` → `ws:`,
/// `https:` → `wss:`, and a bare origin gets `/ws` appended.
fn derive_ws_url(url: &str) -> String {
    let ws = match url.split_once("://") {
        Some(("http", rest)) => format!("ws://{rest}"),
        Some(("https", rest)) => format!("wss://{rest}"),
        _ => url.to_string(),
    };
    // Append `/ws` when the URL carries no path (or only `/`).
    match ws.split_once("://") {
        Some((scheme, rest)) => {
            let path = rest
                .split_once('/')
                .map(|(_, p)| format!("/{p}"))
                .unwrap_or_default();
            if path.is_empty() || path == "/" {
                format!("{scheme}://{rest}/ws")
            } else {
                ws
            }
        }
        None => ws,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toml_section(url: &str, secret: &str) -> TomlVoiceExternalConfig {
        TomlVoiceExternalConfig {
            url: Some(url.into()),
            ws_url: None,
            http_url: None,
            shared_secret: Some(secret.into()),
            token_audience: None,
            token_ttl_seconds: None,
            issuer: None,
        }
    }

    #[test]
    fn ws_url_derivation() {
        assert_eq!(
            derive_ws_url("http://127.0.0.1:8081"),
            "ws://127.0.0.1:8081/ws"
        );
        assert_eq!(
            derive_ws_url("https://voice.example.com"),
            "wss://voice.example.com/ws"
        );
        assert_eq!(
            derive_ws_url("http://127.0.0.1:8081/voice"),
            "ws://127.0.0.1:8081/voice"
        );
    }

    #[test]
    fn missing_section_is_none() {
        let cfg = VoiceConfig::from_env_with_toml(None).unwrap();
        assert!(cfg.external.is_none());
    }

    #[test]
    fn section_requires_url_and_secret() {
        let toml = TomlVoiceExternalConfig {
            url: None,
            shared_secret: Some("x".repeat(64)),
            ..Default::default()
        };
        let err = VoiceConfig::from_env_with_toml(Some(&toml)).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)));
        let toml = TomlVoiceExternalConfig {
            url: Some("http://127.0.0.1:8081".into()),
            shared_secret: None,
            ..Default::default()
        };
        assert!(VoiceConfig::from_env_with_toml(Some(&toml)).is_err());
    }

    #[test]
    fn defaults_applied() {
        let cfg = VoiceConfig::from_env_with_toml(Some(&toml_section(
            "http://127.0.0.1:8081",
            &"s".repeat(64),
        )))
        .unwrap()
        .external
        .unwrap();
        assert_eq!(cfg.ws_url, "ws://127.0.0.1:8081/ws");
        assert_eq!(cfg.http_url, "http://127.0.0.1:8081");
        assert_eq!(cfg.token_audience, "nagent-voice");
        assert_eq!(cfg.token_ttl_seconds, 86_400);
        assert_eq!(cfg.issuer, "nagent-server");
    }

    #[test]
    fn debug_redacts_secret() {
        let cfg = VoiceConfig::from_env_with_toml(Some(&toml_section(
            "http://127.0.0.1:8081",
            "supersecretvalue-supersecretvalue-00",
        )))
        .unwrap();
        let dbg = format!("{:?}", cfg.external.unwrap());
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("supersecretvalue"));
    }

    #[test]
    fn external_section_is_required() {
        let cfg = VoiceConfig::default();
        assert!(cfg.validate().is_err());
        let cfg =
            VoiceConfig::from_env_with_toml(Some(&toml_section("http://127.0.0.1:8081", "short")))
                .unwrap();
        assert!(cfg.validate().is_err(), "weak secret rejected");
        let cfg = VoiceConfig::from_env_with_toml(Some(&toml_section(
            "http://127.0.0.1:8081",
            &"s".repeat(64),
        )))
        .unwrap();
        assert!(cfg.validate().is_ok());
    }
}
