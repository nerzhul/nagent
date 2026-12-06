//! `nagent-voice-service` — standalone STT (Whisper) + TTS (Piper)
//! inference tier for the nagent split deployment (plan
//! 1791998742957).
//!
//! The service is stateless (no DB, no sessions): it verifies the
//! HMAC-SHA256 JWT minted by `nagent-server`'s `GET /api/voice/token`
//! and serves the same `/ws` and `/v1/audio/*` wire as the embedded
//! pipeline:
//!
//! - [`config`] — `voice.toml` parsing (+ `VOICE_*` env overrides);
//! - [`auth`] — JWT verification, bearer middleware, origin check;
//! - [`state`] — the `Arc`-shared [`state::VoiceState`];
//! - [`stt`] — WebSocket STT pipeline (ported from `nagent-server`);
//! - [`tts_routes`] — `POST /v1/audio/speech` + `GET /v1/audio/voices`;
//! - [`router`] — the axum composition root ([`router::build_router`]);
//! - [`rate_limit`] — per-IP token bucket for STT traffic.

#![warn(missing_debug_implementations)]

pub mod auth;
pub mod config;
pub mod rate_limit;
pub mod router;
pub mod state;
pub mod stt;
pub mod tts_routes;

pub use state::{SttState, TtsState, VoiceState};

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use stt_core::{WhisperBackend, WorkerPool, default_worker_count};
use tokio::sync::mpsc;

/// Build the STT sub-state: backend (`[stt].backend` — whisper-rs by
/// default, `mock` for tests/smoke runs), worker pool, session map,
/// result router, watchdog, rate limiter, concurrency caps.
pub async fn build_stt_state(cfg: &config::VoiceServiceConfig) -> anyhow::Result<Option<SttState>> {
    if !cfg.stt.enabled {
        tracing::info!("STT pipeline disabled ([stt].enabled = false); /ws not registered");
        return Ok(None);
    }
    let backend: Arc<dyn WhisperBackend> = build_backend(cfg).await?;
    let backend_info = backend.info();
    tracing::info!(
        backend = %backend_info.name,
        model = %backend_info.model_id,
        size_bytes = backend_info.model_size_bytes,
        "backend ready"
    );

    let worker_count = default_worker_count(&backend_info).max(1);
    let sessions: stt::session::SessionMap = Arc::new(dashmap::DashMap::new());
    let backend_for_pool = Arc::clone(&backend);
    let pool = WorkerPool::spawn(worker_count, move || Arc::clone(&backend_for_pool));
    let job_tx = pool.dispatch();

    let (_resp_tx, resp_rx) = mpsc::channel::<stt_core::InferResponse>(32);
    let _router_shutdown = stt::result_router::ResultRouter::spawn(Arc::clone(&sessions), resp_rx);

    let watchdog_sessions = Arc::clone(&sessions);
    let watchdog_timeout = std::time::Duration::from_millis(30_000);
    tokio::spawn(async move {
        stt::watchdog::run(watchdog_sessions, watchdog_timeout).await;
    });

    Ok(Some(SttState {
        backend,
        sessions,
        job_tx,
        ready: Arc::new(AtomicBool::new(true)),
        rate_limiter: rate_limit::RateLimiter::new(cfg.server.rate_limits.stt_per_min),
        ws_concurrency: stt::ws_concurrency::WsConcurrency::new(
            cfg.server.limits.ws_max_concurrent,
            cfg.server.limits.ws_max_per_ip,
        ),
    }))
}

/// Build the backend selected by `[stt].backend`. The whisper-rs
/// backend is always compiled in; `mock` is a runtime choice for
/// tests and smoke runs without a model file.
async fn build_backend(
    cfg: &config::VoiceServiceConfig,
) -> anyhow::Result<Arc<dyn WhisperBackend>> {
    match cfg.stt.backend {
        config::SttBackendKind::Whisper => {
            let backend =
                stt_core::whisper_backend::WhisperRsBackend::load(&cfg.stt.whisper_model_path)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(Arc::new(backend))
        }
        config::SttBackendKind::Mock => {
            let model_id = std::path::Path::new(&cfg.stt.whisper_model_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("mock-model")
                .to_string();
            Ok(Arc::new(stt_core::MockBackend::new(model_id)))
        }
    }
}

/// Locate the directory containing the bundled `espeak-ng-data/`
/// phoneme + voice tables and expose it via the
/// `PIPER_ESPEAKNG_DATA_DIRECTORY` env var that `espeak-rs` reads at
/// init time. Same logic as `nagent-server`'s `app::setup_espeak_data_dir`
/// (duplicated on purpose — the two binaries do not share a crate for
/// boot helpers, plan 1791998742957 "code drift" note).
pub fn setup_espeak_data_dir() {
    use std::path::PathBuf;

    let find_data = |parent: &std::path::Path| -> Option<PathBuf> {
        let direct = parent.join("espeak-ng-data");
        if direct.is_dir() {
            return Some(parent.to_path_buf());
        }
        let under_share = parent.join("share").join("espeak-ng-data");
        if under_share.is_dir() {
            return Some(parent.join("share"));
        }
        None
    };

    if let Ok(exe) = std::env::current_exe()
        && let Some(target_dir) = exe.parent().and_then(|p| p.parent())
        && let Ok(rd) = std::fs::read_dir(target_dir.join("build"))
    {
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with("espeak-rs-sys-") {
                    return None;
                }
                let out_share = e.path().join("out").join("share");
                let modified = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                find_data(&out_share).map(|p| (modified, p))
            })
            .collect();
        candidates.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        if let Some((_, path)) = candidates.into_iter().next() {
            // FIXME: Audit that the environment access only happens in single-threaded code.
            unsafe { std::env::set_var("PIPER_ESPEAKNG_DATA_DIRECTORY", &path) };
            return;
        }
    }

    for parent in ["/usr/share", "/usr/local/share"] {
        if let Some(p) = find_data(std::path::Path::new(parent)) {
            // FIXME: Audit that the environment access only happens in single-threaded code.
            unsafe { std::env::set_var("PIPER_ESPEAKNG_DATA_DIRECTORY", &p) };
            return;
        }
    }
}
