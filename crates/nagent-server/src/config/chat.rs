//! `chat` — `[chat]` section: runtime master switch for the
//! Discussion-mode chat UI.
//!
//! `llm.enabled` only toggles the instance-wide `internal` LLM
//! provider (per-user providers keep working through the `/v1/*`
//! proxy either way); `chat.enabled` is the switch that actually
//! turns the chat feature off. When `false`, `/api/features` exposes
//! `chat: false` and the frontend hides the Discussion tab and shows
//! the disabled notice. Defaults to `true`.

use crate::config::file::TomlChatConfig;
use crate::config::{env_opt, resolve_primitive, ConfigError};

/// Runtime configuration of the chat feature.
#[derive(Debug, Clone)]
pub struct ChatConfig {
    /// Master switch for the Discussion-mode chat UI. When `false`
    /// the frontend hides the chat tab regardless of which LLM
    /// providers are available.
    pub enabled: bool,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl ChatConfig {
    pub fn from_env_with_toml(toml: Option<&TomlChatConfig>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let toml = toml.cloned().unwrap_or_default();
        let enabled = resolve_primitive(
            env_opt("CHAT_ENABLED").as_deref(),
            toml.enabled,
            defaults.enabled,
            "CHAT_ENABLED",
        )?;
        Ok(Self { enabled })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_enabled() {
        let cfg = ChatConfig::from_env_with_toml(None).expect("config");
        assert!(cfg.enabled);
    }
}
