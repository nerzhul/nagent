//! `nagent-voice-service` entry point: load `voice.toml`, init
//! tracing, build the STT/TTS state, serve the axum router (plan
//! 1791998742957).

use std::net::SocketAddr;
use std::sync::Arc;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use nagent_voice_service::{build_stt_state, config, router::build_router, state::VoiceState};

/// Standalone STT + TTS inference service for the nagent split
/// deployment.
#[derive(Debug, Parser)]
#[command(name = "nagent-voice-service", version, about)]
struct Cli {
    /// Path to the voice-service TOML config. Falls back to
    /// `VOICE_SERVICE_CONFIG`, then `/etc/nagent/voice.toml`, then
    /// `./voice.toml` when present.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<std::process::ExitCode> {
    let cli = Cli::parse();
    init_tracing();

    let cfg = config::load(cli.config.as_deref()).map_err(|e| anyhow::anyhow!("{e}"))?;
    let bind_addr: SocketAddr = cfg
        .bind_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid bind_addr {:?}: {e}", cfg.bind_addr))?;

    let auth = Arc::new(nagent_voice_service::auth::AuthState::from_section(
        &cfg.auth,
    ));
    tracing::info!(
        audience = %cfg.auth.token_audience,
        issuer = %cfg.auth.expected_issuer,
        leeway_seconds = cfg.auth.leeway_seconds,
        allowed_origins = ?cfg.auth.allowed_origins,
        "auth configured (shared_secret redacted)"
    );

    let stt = build_stt_state(&cfg).await?;

    nagent_voice_service::setup_espeak_data_dir();
    let tts = nagent_tts::TtsEngine::load(&nagent_tts::TtsSettings::from(&cfg.tts))
        .await
        .map_err(|e| anyhow::anyhow!("TTS init failed: {e}"))?
        .map(|engine| nagent_voice_service::state::TtsState {
            engine: Arc::new(engine),
        });
    if tts.is_some() {
        tracing::info!("TTS engine ready; /v1/audio/* registered");
    } else {
        tracing::info!("TTS disabled; /v1/audio/* not registered");
    }

    let state = Arc::new(VoiceState {
        auth,
        stt,
        tts,
        config: Arc::new(cfg),
    });
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!("nagent-voice-service listening on http://{bind_addr}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(std::process::ExitCode::SUCCESS)
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("info,nagent_voice_service=debug,stt_core=debug,whisper_rs=debug")
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
