//! Per-subsystem state for the voice service.
//!
//! The service is stateless across restarts (no DB); this struct is
//! the single `Arc`-shared state built once at boot by `main`.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use stt_core::{PoolDispatch, WhisperBackend};

use crate::auth::AuthState;
use crate::config::VoiceServiceConfig;
use crate::rate_limit::RateLimiter;
use crate::stt::session::SessionMap;
use crate::stt::ws_concurrency::WsConcurrency;

/// STT pipeline sub-state. `Some` when `[stt].enabled = true`.
#[derive(Clone)]
pub struct SttState {
    pub backend: Arc<dyn WhisperBackend>,
    pub sessions: SessionMap,
    pub job_tx: PoolDispatch,
    pub ready: Arc<AtomicBool>,
    pub rate_limiter: RateLimiter,
    pub ws_concurrency: WsConcurrency,
}

impl std::fmt::Debug for SttState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SttState")
            .field("backend", &"<dyn WhisperBackend>")
            .field("sessions", &self.sessions)
            .field("job_tx", &self.job_tx)
            .field("ready", &self.ready)
            .field("rate_limiter", &self.rate_limiter)
            .field("ws_concurrency", &self.ws_concurrency)
            .finish()
    }
}

/// TTS sub-state. `Some` when `[tts].enabled = true`.
#[derive(Clone)]
pub struct TtsState {
    pub engine: Arc<nagent_tts::TtsEngine>,
}

impl std::fmt::Debug for TtsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtsState")
            .field("engine", &"<TtsEngine>")
            .finish()
    }
}

/// Top-level shared state injected into every axum handler.
#[derive(Clone)]
pub struct VoiceState {
    pub auth: Arc<AuthState>,
    pub stt: Option<SttState>,
    pub tts: Option<TtsState>,
    pub config: Arc<VoiceServiceConfig>,
}

impl std::fmt::Debug for VoiceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceState")
            .field("auth", &self.auth)
            .field("stt", &self.stt)
            .field("tts", &self.tts)
            .field("bind_addr", &self.config.bind_addr)
            .finish()
    }
}

// `FromRef` so the TTS handlers can extract their sub-state from the
// router's `Arc<VoiceState>`.
impl axum::extract::FromRef<Arc<VoiceState>> for TtsState {
    fn from_ref(state: &Arc<VoiceState>) -> Self {
        state
            .tts
            .clone()
            .expect("TTS handler reached without a TtsState on VoiceState (check [tts].enabled)")
    }
}
