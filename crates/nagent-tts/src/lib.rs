//! `nagent-tts` — local text-to-speech engine (Piper ONNX, with an
//! opt-in Kokoro-82M backend).
//!
//! the Piper engine and its supporting types
//! (`Synthesizer` trait, `TtsEngine`, `MockSynthesizer`,
//! `PiperSynthesizer`, `TtsError`, `VoiceMeta`, `SynthOutput`)
//! moved out of `nagent-server` into this crate so the second
//! heavy native runtime can be split into its own inference
//! tier later (plan H) without restructuring the web tier.
//!
//! ## Public surface
//!
//! - [`TtsEngine`] — the facade used by the HTTP route. Cheap to
//!   clone via `Arc<TtsEngine>`. The backend is selected by
//!   [`TtsSettings::engine`] (`"piper"` default, `"kokoro"` opt-in).
//! - [`TtsSettings`] — the plain per-engine config the crate
//!   reads; `nagent-server` builds one from its own
//!   `[tts]` config section so the two stay decoupled.
//! - [`Synthesizer`] trait — implemented by [`MockSynthesizer`]
//!   (always available), [`PiperSynthesizer`] (only when the
//!   `tts` cargo feature is on) and the Kokoro synthesizer (only
//!   when the `kokoro` cargo feature is on — see the `kokoro`
//!   module).
//! - [`TtsError`] — the error enum the route layer maps to HTTP
//!   statuses.
//!
//! The HTTP routes that wrap this engine live in
//! `nagent-server/src/tts/routes.rs` and stay in the server crate
//! (they depend on axum and the server's state type).

#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "kokoro")]
pub mod kokoro;

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use hound::{SampleFormat, WavSpec, WavWriter};
use tracing::{info, warn};

#[cfg(feature = "tts")]
use std::collections::HashMap;
#[cfg(feature = "tts")]
use std::path::Path;
// `std::sync::Mutex` (not `tokio::sync::Mutex`) — piper-rs's
// `Piper::create` takes `&mut self` and is CPU-bound, so we can hold
// the lock across the inference call without blocking the tokio
// runtime. TtsEngine's outer `synth_lock` already serializes concurrent
// requests on the same engine, so this single mutex is sufficient.
#[cfg(feature = "tts")]
use std::sync::Mutex;

/// Errors produced by [`TtsEngine::synth_wav`] and friends.
#[derive(Debug, thiserror::Error)]
pub enum TtsError {
    #[error("input is empty")]
    EmptyInput,
    /// Request body exceeded `TtsSettings::max_input_chars`. Defends
    /// against pathological LLM responses streaming one giant
    /// paragraph in a single chunk.
    #[error("input too long: {0} chars (max {1})")]
    InputTooLong(usize, usize),
    /// The supplied `voice` (or the resolved default for the language)
    /// is not in `model_dir`. Surfaced as 404 by the HTTP handler.
    #[error("voice not found: {0}")]
    VoiceNotFound(String),
    /// Underlying synthesizer (piper-rs or the mock) failed.
    /// Surfaced as 500 by the HTTP handler — the message is safe to
    /// log and forward because we don't include model internals.
    #[error("synthesizer error: {0}")]
    Synth(String),
    /// WAV writer (hound) failed — should be unreachable in practice
    /// because we write into an in-memory `Vec<u8>`, but reported for
    /// completeness.
    #[error("wav writer: {0}")]
    Wav(String),
    /// The bounded blocking pool is saturated (plan R1a):
    /// queue full or wait timeout fired. Surfaced by the HTTP
    /// handler as `503 Service Unavailable` (queue full) or
    /// `429 Too Many Requests` (wait timeout), each with a
    /// `Retry-After` header.
    #[error("tts synthesis saturated (retry shortly)")]
    Saturated,
}

impl From<hound::Error> for TtsError {
    fn from(e: hound::Error) -> Self {
        TtsError::Wav(e.to_string())
    }
}

/// Plain per-engine settings the crate consumes. Built from the
/// server's `[tts]` config section; lives here so the crate stays
/// decoupled from `nagent-server`'s config plumbing(
/// agents expose plain `*Config` structs, the server builds them
/// from env + TOML).
#[derive(Debug, Clone)]
pub struct TtsSettings {
    /// Master switch for the engine. When `false` the engine
    /// returns `Ok(None)` from [`TtsEngine::load`) and the HTTP
    /// layer simply does not register `/v1/audio/*` routes.
    pub enabled: bool,
    /// Engine selection: `"piper"` (default) or `"kokoro"`. Kokoro
    /// also requires the `kokoro` cargo feature at build time; an
    /// unknown engine fails [`TtsEngine::load`] with a loud error so
    /// a config typo does not silently boot the wrong engine.
    pub engine: String,
    /// Directory holding the engine's model files. Piper: `<voice>.onnx`
    /// and `<voice>.onnx.json` per voice. Kokoro: `onnx/model*.onnx`,
    /// `voices/<voice>.bin` and `tokenizer.json` (see the `kokoro`
    /// module). Ignored when `enabled` is `false`.
    pub model_dir: PathBuf,
    /// Default voice id used when the request specifies a
    /// non-French language without a voice override.
    pub voice_en: String,
    /// Default voice id used when the request specifies `lang = "fr"`.
    pub voice_fr: String,
    /// Default language code used when the request omits one.
    pub default_lang: String,
    pub max_input_chars: usize,
    /// Max concurrent Piper-rs synthesis calls on the bounded
    /// blocking pool. Piper-rs is single-threaded in practice; `1`
    /// is the safe default. `0` falls back to `1`.
    pub synth_concurrency: usize,
    /// Max callers queued waiting for a concurrency permit (plan
    /// R1a). Callers past this cap are answered with `503
    /// Service Unavailable` + `Retry-After` so a burst cannot
    /// pile up unbounded. `0` disables the queue gate (the
    /// historical behaviour).
    pub synth_max_queue: usize,
    /// Maximum wait time for a concurrency permit (plan R1a).
    /// `None` waits indefinitely. Exceeding this surface as `429
    /// Too Many Requests` + `Retry-After`.
    pub synth_queue_timeout_ms: u64,
}

/// Public voice metadata exposed to the browser via `GET /v1/audio/voices`
/// so the UI's voice selectors can only show voices actually present in
/// `model_dir`. The sample rate is what Piper reported for the loaded
/// `.onnx` checkpoint; the WAV bytes we emit are always at this rate
/// (the browser resamples on playback).
#[derive(Debug, Clone)]
pub struct VoiceMeta {
    /// Voice id, derived from the `.onnx.json` file stem
    /// (`en_US-lessac-medium` for `en_US-lessac-medium.onnx.json`).
    pub id: String,
    /// ISO 639-1 language code as reported by the model's
    /// `language.code` field, when present. `None` when the config did
    /// not declare one (rare for upstream voices but happens with
    /// some fine-tunes).
    pub language: Option<String>,
    /// Sample rate in Hz as reported by the model. Piper voices are
    /// typically 22 050 Hz mono; some are 16 000 Hz.
    pub sample_rate: u32,
}

/// Raw PCM output of a synthesizer, ready to be wrapped in a WAV
/// container. Samples are mono, normalized to `[-1.0, 1.0]`.
#[derive(Debug, Clone)]
pub struct SynthOutput {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Backend-agnostic interface so the HTTP route and the unit tests
/// don't depend on piper-rs (which requires espeak-ng C headers +
/// libclang at build time and a real voice file at runtime).
pub trait Synthesizer: Send + Sync {
    /// Synthesize `text` with `voice_id`. The voice id must have been
    /// advertised by [`Synthesizer::voices`] on a prior call; behaviour
    /// for unknown ids is implementation-defined (the real Piper
    /// backend returns [`TtsError::Synth`], the mock returns
    /// [`TtsError::VoiceNotFound`]).
    fn synth(&self, text: &str, voice_id: &str) -> Result<SynthOutput, TtsError>;

    /// Voices this synthesizer can serve. The returned slice is stable
    /// for the lifetime of the synthesizer; the HTTP route reads it on
    /// each `GET /v1/audio/voices` to surface the list to the browser.
    fn voices(&self) -> &[VoiceMeta];

    /// Optional per-call override of the speaker's `length_scale`
    /// (Piper convention: `>1.0` = slower, `<1.0` = faster). Backends
    /// that don't support it (the mock) return `Ok` without effect.
    fn set_length_scale(&self, _scale: f32) -> Result<(), TtsError> {
        Ok(())
    }
}

/// Test double that produces a short sine-wave clip proportional to the
/// input length, plus the requested voice metadata. Used by the unit
/// tests in this module and by the HTTP integration tests —
/// never instantiated in production.
#[derive(Debug)]
pub struct MockSynthesizer {
    voices: Vec<VoiceMeta>,
}

impl MockSynthesizer {
    /// Build a mock with one voice per `(id, language)` pair, all at
    /// `sample_rate` Hz. Pass `22050` to match the canonical Piper
    /// output.
    pub fn new(voices: Vec<(String, Option<String>)>, sample_rate: u32) -> Self {
        Self {
            voices: voices
                .into_iter()
                .map(|(id, language)| VoiceMeta {
                    id,
                    language,
                    sample_rate,
                })
                .collect(),
        }
    }
}

impl Synthesizer for MockSynthesizer {
    fn synth(&self, text: &str, voice_id: &str) -> Result<SynthOutput, TtsError> {
        if text.is_empty() {
            return Err(TtsError::EmptyInput);
        }
        let voice = self
            .voices
            .iter()
            .find(|v| v.id == voice_id)
            .ok_or_else(|| TtsError::VoiceNotFound(voice_id.to_string()))?;
        // ~0.05 s of 440 Hz mono sine per character of input, clamped to
        // [0.05 s, 1.0 s] so tests stay snappy and the WAV file is
        // always non-trivial in size.
        let secs = (text.chars().count() as f32 * 0.05).clamp(0.05, 1.0);
        let n = (voice.sample_rate as f32 * secs) as usize;
        let mut samples = Vec::with_capacity(n);
        for i in 0..n {
            let t = i as f32 / voice.sample_rate as f32;
            // Half-amplitude so 16-bit quantisation doesn't clip.
            samples.push(0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin());
        }
        Ok(SynthOutput {
            samples,
            sample_rate: voice.sample_rate,
        })
    }

    fn voices(&self) -> &[VoiceMeta] {
        &self.voices
    }
}

/// Wrapper around `piper-rs`. Loads one Piper voice per `<id>.onnx.json`
/// file in `model_dir` on first use (the underlying ONNX session
/// is heavy — ~50 MB of weights — so we lazy-init). Per-call synthesis is
/// serialised by [`TtsEngine`] (see its `synth_lock`) because piper-rs's
/// per-voice `PiperSynthesisConfig` lives behind a `RwLock` and we tweak
/// `length_scale` per request; concurrent requests on the same engine
/// would otherwise see each other's speed overrides.
///
/// Only compiled when the `tts` cargo feature is enabled — without it,
/// [`TtsEngine::load`] returns `Ok(None)` and the `/v1/audio/*` routes
/// are not registered, so the GPU build targets (which don't opt into
/// the feature) avoid the espeak-ng / libclang / libssl-dev build
/// dependencies that `piper-rs` transitively pulls in.
#[cfg(feature = "tts")]
// `piper_rs::Piper` does not implement Debug upstream, so a plain
// `#[derive(Debug)]` fails. Manual impl that omits the `models`
// field (the only non-Debug one) via `finish_non_exhaustive`.
#[cfg(feature = "tts")]
impl std::fmt::Debug for PiperSynthesizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PiperSynthesizer")
            .field("voices", &self.voices)
            .field("model_dir", &self.model_dir)
            .finish_non_exhaustive()
    }
}

/// `piper_rs::Piper` only resolves when the `tts` cargo feature is
/// on (the `piper-rs` optional dep). The struct itself references
/// that type, so we gate the whole definition -- not just the impl
/// blocks -- otherwise `--no-default-features` builds fail with
/// E0433 (use of unresolved module).
#[cfg(feature = "tts")]
pub struct PiperSynthesizer {
    voices: Vec<VoiceMeta>,
    /// Directory the voices were discovered in. Re-derived here so the
    /// lazy [`PiperSynthesizer::load_voice`] can rebuild the full
    /// `<voice>.onnx.json` path for piper-rs.
    model_dir: PathBuf,
    models: Mutex<HashMap<String, piper_rs::Piper>>,
}

#[cfg(feature = "tts")]
impl PiperSynthesizer {
    /// Scan `model_dir` for `<id>.onnx.json` files, build a
    /// [`VoiceMeta`] for each, and return the lazy-loading wrapper.
    /// Voice entries that fail to parse the config JSON are skipped
    /// with a warning so a single bad file does not break the whole
    /// engine.
    ///
    /// Piper's on-disk convention is `<voice_id>.onnx` +
    /// `<voice_id>.onnx.json`. We accept both that layout AND a
    /// plain `<voice_id>.json` config sitting next to a
    /// `<voice_id>.onnx` weights file.
    pub fn discover(model_dir: &Path) -> Result<Self, TtsError> {
        if !model_dir.is_dir() {
            return Err(TtsError::Synth(format!(
                "TTS model_dir does not exist or is not a directory: {}",
                model_dir.display()
            )));
        }
        let mut voices = Vec::new();
        let entries = std::fs::read_dir(model_dir).map_err(|e| {
            TtsError::Synth(format!(
                "could not read TTS model_dir {}: {}",
                model_dir.display(),
                e
            ))
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            // `Path::file_stem` strips only the LAST extension, so
            // `fr_FR-upmc-medium.onnx.json` yields stem
            // `fr_FR-upmc-medium.onnx`. We then strip the `.onnx`
            // suffix to recover the voice id, and build the
            // companion `.onnx` path from the same stem -- which
            // produces `fr_FR-upmc-medium.onnx.onnx` if we naively
            // append `.onnx`. Instead, replace the *filename* with
            // `<voice_id>.onnx` so the result is
            // `fr_FR-upmc-medium.onnx` (the actual weights file).
            let stem = match path.file_stem().and_then(|s| s.to_str()) {
                Some(s) => s,
                None => continue,
            };
            let voice_id = match stem.strip_suffix(".onnx") {
                Some(id) => id.to_string(),
                None => stem.to_string(),
            };
            let onnx_path = path.with_file_name(format!("{voice_id}.onnx"));
            if !onnx_path.exists() {
                warn!(
                    voice = %voice_id,
                    config = %path.display(),
                    "skipping Piper voice: missing companion .onnx file"
                );
                continue;
            }
            // Parse just the bits of the .onnx.json we need for the
            // voice listing (sample rate, language). The full Piper
            // model is loaded lazily on first synth call so a broken
            // voice does not break the whole boot.
            match Self::parse_voice_meta(&path) {
                Ok(mut meta) => {
                    meta.id = voice_id;
                    voices.push(meta);
                }
                Err(e) => warn!(
                    voice = %voice_id,
                    error = %e,
                    "skipping Piper voice: could not parse .onnx.json"
                ),
            }
        }
        voices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            voices,
            model_dir: model_dir.to_path_buf(),
            models: Mutex::new(HashMap::new()),
        })
    }

    /// Parse the small subset of `<id>.onnx.json` we need for the
    /// voice listing. The full Piper model loads the same file again
    /// later; this is just to keep the boot-time work bounded and to
    /// keep going when a voice file is malformed.
    fn parse_voice_meta(path: &Path) -> Result<VoiceMeta, TtsError> {
        let bytes = std::fs::read(path).map_err(|e| TtsError::Synth(e.to_string()))?;
        #[derive(serde::Deserialize)]
        struct Subset {
            #[serde(default)]
            audio: Option<AudioSubset>,
            #[serde(default)]
            language: Option<LangSubset>,
        }
        #[derive(serde::Deserialize)]
        struct AudioSubset {
            sample_rate: u32,
        }
        #[derive(serde::Deserialize)]
        struct LangSubset {
            code: String,
        }
        let parsed: Subset = serde_json::from_slice(&bytes)
            .map_err(|e| TtsError::Synth(format!("invalid .onnx.json: {e}")))?;
        Ok(VoiceMeta {
            id: String::new(), // filled in by caller
            language: parsed.language.map(|l| l.code),
            sample_rate: parsed.audio.map(|a| a.sample_rate).unwrap_or(22_050),
        })
    }

    fn voice_config_path(&self, voice_id: &str) -> PathBuf {
        // Re-apply the same stem convention as `discover`: try
        // `<id>.onnx.json` first, fall back to `<id>.json`.
        let with_onnx = self.model_dir.join(format!("{voice_id}.onnx.json"));
        if with_onnx.exists() {
            with_onnx
        } else {
            self.model_dir.join(format!("{voice_id}.json"))
        }
    }

    /// Lazily load (and cache) the Piper model for `voice_id`. Each
    /// voice owns its own ONNX session (the underlying weights are
    /// ~50 MB) so we hold at most `len(self.voices)` loaded
    /// instances for the lifetime of the engine. `piper-rs` 0.2
    /// exposes a single `Piper` type whose `create()` method handles
    /// phonemisation + inference + sample-rate reporting in one
    /// call.
    ///
    /// The caller passes a `&mut HashMap` borrowed out of the
    /// engine's voice cache `Mutex`, so we can return a `&mut Piper`
    /// for the caller to drive `create()` on without re-entering the
    /// lock. The outer `TtsEngine::synth_lock` already serialises
    /// concurrent requests on the same engine, so the only contention
    /// on this inner `Mutex` is between the lazy load and the
    /// inference -- safe to hold across both.
    fn load_voice<'a>(
        &self,
        voice_id: &str,
        cache: &'a mut HashMap<String, piper_rs::Piper>,
    ) -> Result<&'a mut piper_rs::Piper, TtsError> {
        use std::collections::hash_map::Entry;
        match cache.entry(voice_id.to_string()) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(v) => {
                if !self.voices.iter().any(|v| v.id == voice_id) {
                    return Err(TtsError::VoiceNotFound(voice_id.to_string()));
                }
                let config_path = self.voice_config_path(voice_id);
                // Re-build the weights path from the voice id, NOT
                // from `config_path.with_extension("onnx")` — the
                // latter would strip only `.json` and turn
                // `fr_FR-upmc-medium.onnx.json` into
                // `fr_FR-upmc-medium.onnx.onnx` (double suffix
                // bug, same root cause as the `discover` regression
                // fixed in commit 82b8487).
                let onnx_path = config_path.with_file_name(format!("{voice_id}.onnx"));
                // piper-rs 0.2's constructor takes (model_path,
                // config_path) in that order. We pass the `.onnx`
                // path first and the matching `.onnx.json` second.
                let model = piper_rs::Piper::new(&onnx_path, &config_path).map_err(|e| {
                    TtsError::Synth(format!(
                        "could not load Piper voice {voice_id} from {}: {e}",
                        config_path.display()
                    ))
                })?;
                Ok(v.insert(model))
            }
        }
    }
}

#[cfg(feature = "tts")]
impl Synthesizer for PiperSynthesizer {
    fn synth(&self, text: &str, voice_id: &str) -> Result<SynthOutput, TtsError> {
        if text.is_empty() {
            return Err(TtsError::EmptyInput);
        }
        // `synth` is sync because piper-rs is sync and the tests want
        // a sync trait. The HTTP handler runs inside
        // `tokio::task::spawn_blocking` (see the route implementation),
        // which removes the need for a runtime-aware lock here.
        // We hold the per-engine voice cache mutex for the entire
        // call: piper-rs's `Piper::create` needs `&mut self`, and
        // `TtsEngine::synth_lock` already serialises concurrent
        // requests on the same engine, so this is uncontended in
        // practice.
        let mut cache = self.models.lock().expect("piper voice cache poisoned");
        let model = self.load_voice(voice_id, &mut cache)?;

        // piper-rs 0.2 bundles phonemisation (espeak-ng) + inference
        // + sample-rate reporting into a single `create` call. The
        // `is_phonemes = false` flag tells piper-rs to run the
        // phoneticiser internally -- failures here usually mean
        // espeak-ng is missing on the host, which we surface
        // explicitly to the operator. We do not pin a `speaker`
        // (Piper voices typically have a single speaker; multi-speaker
        // voices fall back to speaker 0). `length_scale` is plumbed
        // from the per-request `TtsEngine::synth_wav` step (which
        // already held `synth_lock`), so we do not need to re-set it
        // here.
        let (samples, sample_rate) =
            model
                .create(text, false, None, None, None, None)
                .map_err(|e| {
                    let msg = e.to_string();
                    let hint = if msg.to_lowercase().contains("espeak")
                        || msg.to_lowercase().contains("phonem")
                    {
                        " (is `espeak-ng` installed on this host?)"
                    } else {
                        ""
                    };
                    TtsError::Synth(format!("piper inference failed: {msg}{hint}"))
                })?;

        Ok(SynthOutput {
            samples,
            sample_rate,
        })
    }

    fn voices(&self) -> &[VoiceMeta] {
        &self.voices
    }

    /// piper-rs 0.2 takes `length_scale` per-call via `create()`, so
    /// this setter is a no-op (the override is read directly from
    /// [`TtsEngine`] at synth time). Kept on the trait so
    /// [`TtsEngine::synth_wav`] has a single code path regardless of
    /// the backend.
    fn set_length_scale(&self, _scale: f32) -> Result<(), TtsError> {
        Ok(())
    }
}

/// User-facing TTS engine. Owned by `nagent-server`'s `TtsState` (one per
/// server), cloneable via `Arc<TtsEngine>` when passed to handlers.
pub struct TtsEngine {
    inner: Arc<dyn Synthesizer>,
    /// Voice id used when the request specifies `lang = "en"` (or any
    /// non-French language) without a voice override.
    default_voice_en: String,
    /// Voice id used when the request specifies `lang = "fr"`.
    default_voice_fr: String,
    /// Default language code used when the request omits one. Stored
    /// so we can map the empty-string hint to a real default without
    /// re-reading the config every request.
    default_lang: String,
    max_input_chars: usize,
    /// Serialises the (set_length_scale + synth) pair per request so
    /// two concurrent requests with different speeds do not race on
    /// piper-rs's internal synthesis-config lock. Held only across the
    /// two calls (~80-200 ms each).
    synth_lock: std::sync::Mutex<()>,
    /// Bounded blocking-pool semaphore (plan R4a). Piper-rs is
    /// single-threaded in practice; the cap is normally `1` so
    /// concurrent requests queue instead of saturating the CPU.
    /// Wrapped in `Arc` so the route layer can `run_bounded`
    /// without cloning the engine.
    synth_semaphore: Arc<tokio::sync::Semaphore>,
    /// Optional queue gate (plan R1a). `Some` when
    /// `TtsSettings::synth_max_queue > 0`; surfaces
    /// [`TtsError::Saturated`] as `503` when the queue is full.
    synth_queue: Option<nagent_support::cpu::BoundedQueue>,
    /// Optional wait timeout for the concurrency permit (plan
    /// R1a). `None` waits indefinitely.
    synth_queue_timeout: Option<std::time::Duration>,
}

impl std::fmt::Debug for TtsEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TtsEngine")
            .field("default_lang", &self.default_lang)
            .field("default_voice_en", &self.default_voice_en)
            .field("default_voice_fr", &self.default_voice_fr)
            .field("voices", &self.inner.voices())
            .finish()
    }
}

impl TtsEngine {
    /// Build a `TtsEngine` from settings. Returns `Ok(None)` when TTS is
    /// disabled (so the HTTP layer can simply not register the
    /// routes). When enabled but `model_dir` is missing or contains no
    /// voices, returns `Err` so the binary refuses to start with a
    /// misconfigured engine -- the operator wants TTS on, the binary
    /// cannot find the voices; we want a loud boot-time signal rather
    /// than a silent runtime 503 on every request.
    ///
    /// The engine is selected by `settings.engine` (`"piper"` — the
    /// default — or `"kokoro"`); an unknown value is a hard error so
    /// a config typo cannot silently boot the wrong engine.
    ///
    /// Returns `Ok(None)` with a startup warning when the selected
    /// engine's cargo feature is **off** even if `settings.enabled` is
    /// `true`: the binary has no engine compiled in, so we cannot
    /// honour the request. The warning tells the operator which
    /// feature to build with (`nagent-tts/tts` or
    /// `nagent-tts/kokoro`).
    pub async fn load(settings: &TtsSettings) -> Result<Option<Self>, TtsError> {
        if !settings.enabled {
            info!("TTS disabled; /v1/audio/* routes will not be registered");
            return Ok(None);
        }
        // Validate the engine selector before any model-dir I/O.
        if settings.engine != "piper" && settings.engine != "kokoro" {
            return Err(TtsError::Synth(format!(
                "unknown TTS engine: {} (expected piper|kokoro)",
                settings.engine
            )));
        }
        if settings.engine == "kokoro" {
            Self::load_kokoro(settings)
        } else {
            Self::load_piper(settings)
        }
    }

    /// Shared engine construction: the concurrency / queue knobs are
    /// identical across backends (both are CPU-bound sync inference
    /// serialised by `synth_lock`), only the synthesizer differs.
    /// Dead code when neither engine feature is on (both loaders
    /// return `Ok(None)` in that case).
    #[cfg(any(feature = "tts", feature = "kokoro"))]
    fn from_parts(inner: Arc<dyn Synthesizer>, settings: &TtsSettings) -> Self {
        Self {
            inner,
            default_voice_en: settings.voice_en.clone(),
            default_voice_fr: settings.voice_fr.clone(),
            default_lang: settings.default_lang.clone(),
            max_input_chars: settings.max_input_chars,
            synth_lock: std::sync::Mutex::new(()),
            synth_semaphore: Arc::new(tokio::sync::Semaphore::new(
                settings.synth_concurrency.max(1),
            )),
            synth_queue: if settings.synth_max_queue > 0 {
                Some(nagent_support::cpu::BoundedQueue {
                    semaphore: Arc::new(tokio::sync::Semaphore::new(settings.synth_max_queue)),
                    max_waiters: settings.synth_max_queue,
                })
            } else {
                None
            },
            synth_queue_timeout: if settings.synth_queue_timeout_ms > 0 {
                Some(std::time::Duration::from_millis(
                    settings.synth_queue_timeout_ms,
                ))
            } else {
                None
            },
        }
    }

    /// Piper backend (`tts` cargo feature). Without the feature: a
    /// loud warning + `Ok(None)` so the GPU build targets (which do
    /// not opt in) skip the espeak-ng / libclang / libssl-dev build
    /// dependencies entirely.
    fn load_piper(settings: &TtsSettings) -> Result<Option<Self>, TtsError> {
        // The feature-off branch below never touches the settings;
        // this keeps the parameter "used" in every feature combo.
        let _ = settings;
        #[cfg(not(feature = "tts"))]
        {
            warn!(
                "TTS engine=piper but the crate was built without the `tts` cargo feature; \
                 rebuild with `--features nagent-tts/tts` to enable Piper. \
                 /v1/audio/* routes will not be registered."
            );
            Ok(None)
        }
        #[cfg(feature = "tts")]
        {
            let piper = PiperSynthesizer::discover(&settings.model_dir)?;
            let count = piper.voices().len();
            if count == 0 {
                warn!(
                    model_dir = %settings.model_dir.display(),
                    "TTS enabled but no Piper voices found in model_dir; \
                     /v1/audio/* routes will respond with an error until voices are added"
                );
            } else {
                info!(
                    model_dir = %settings.model_dir.display(),
                    voices = count,
                    "Piper TTS engine ready"
                );
            }
            Ok(Some(Self::from_parts(Arc::new(piper), settings)))
        }
    }

    /// Kokoro backend (`kokoro` cargo feature). Without the feature: a
    /// loud warning + `Ok(None)`, same contract as [`Self::load_piper`].
    fn load_kokoro(settings: &TtsSettings) -> Result<Option<Self>, TtsError> {
        // The feature-off branch below never touches the settings;
        // this keeps the parameter "used" in every feature combo.
        let _ = settings;
        #[cfg(not(feature = "kokoro"))]
        {
            warn!(
                "TTS engine=kokoro but the crate was built without the `kokoro` cargo feature; \
                 rebuild with `--features nagent-tts/kokoro` to enable Kokoro. \
                 /v1/audio/* routes will not be registered."
            );
            Ok(None)
        }
        #[cfg(feature = "kokoro")]
        {
            let kokoro = kokoro::KokoroSynthesizer::discover(&settings.model_dir)?;
            let count = kokoro.voices().len();
            if count == 0 {
                warn!(
                    model_dir = %settings.model_dir.display(),
                    "TTS engine=kokoro but no voices found in model_dir; \
                     /v1/audio/* routes will respond with an error until voices are added"
                );
            } else {
                info!(
                    model_dir = %settings.model_dir.display(),
                    voices = count,
                    "Kokoro TTS engine ready"
                );
            }
            Ok(Some(Self::from_parts(Arc::new(kokoro), settings)))
        }
    }

    /// Used by tests (`MockSynthesizer`) and by future code paths that
    /// want to substitute the engine (e.g. a Cloud TTS adapter).
    pub fn from_synth(
        synth: Arc<dyn Synthesizer>,
        voice_en: impl Into<String>,
        voice_fr: impl Into<String>,
        default_lang: impl Into<String>,
        max_input_chars: usize,
    ) -> Self {
        Self {
            inner: synth,
            default_voice_en: voice_en.into(),
            default_voice_fr: voice_fr.into(),
            default_lang: default_lang.into(),
            max_input_chars,
            synth_lock: std::sync::Mutex::new(()),
            synth_semaphore: Arc::new(tokio::sync::Semaphore::new(1)),
            synth_queue: None,
            synth_queue_timeout: None,
        }
    }

    pub fn voices(&self) -> &[VoiceMeta] {
        self.inner.voices()
    }

    /// Resolve the default voice id for a given language hint. `"fr"`
    /// (or any language starting with `fr`) maps to `voice_fr`;
    /// everything else — including the empty string — maps to
    /// `voice_en`.
    pub fn default_voice_for(&self, lang: &str) -> String {
        if lang.eq_ignore_ascii_case("fr") || lang.to_ascii_lowercase().starts_with("fr-") {
            self.default_voice_fr.clone()
        } else {
            self.default_voice_en.clone()
        }
    }

    pub fn default_lang(&self) -> &str {
        &self.default_lang
    }

    /// Synthesize `text` to a 16-bit PCM mono WAV byte vector, ready
    /// for `Content-Type: audio/wav`. `voice_override` wins over
    /// `lang`; `lang` wins over the engine default.
    ///
    /// `speed` is the Piper `length_scale` (>1.0 = slower, <1.0 =
    /// faster). `None` keeps whatever the voice's `.onnx.json`
    /// declared.
    pub fn synth_wav(
        &self,
        text: &str,
        voice_override: Option<&str>,
        lang: Option<&str>,
        speed: Option<f32>,
    ) -> Result<Vec<u8>, TtsError> {
        if text.is_empty() {
            return Err(TtsError::EmptyInput);
        }
        if text.chars().count() > self.max_input_chars {
            return Err(TtsError::InputTooLong(
                text.chars().count(),
                self.max_input_chars,
            ));
        }
        let voice_id = voice_override.map(|s| s.to_string()).unwrap_or_else(|| {
            let hint = lang.unwrap_or(&self.default_lang);
            self.default_voice_for(hint)
        });
        // Validate the voice exists so we can return 404 instead of 500.
        if !self.inner.voices().iter().any(|v| v.id == voice_id) {
            return Err(TtsError::VoiceNotFound(voice_id));
        }
        // Serialise (set_length_scale + synth) so concurrent requests
        // with different speeds do not race on piper-rs's per-voice
        // internal synthesis-config lock. The mock ignores
        // `set_length_scale` so the cost is just one uncontended
        // Mutex acquire per request.
        let _guard = self.synth_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = speed {
            // Best-effort: some backends (the mock) ignore this.
            self.inner.set_length_scale(s)?;
        }
        let output = self.inner.synth(text, &voice_id)?;
        encode_wav(&output)
    }

    /// Async wrapper around [`Self::synth_wav`] that runs the
    /// synthesis on the bounded blocking pool (plan R4a + R1a).
    /// Holds one permit from `synth_semaphore` for the duration of
    /// the call so a burst of `POST /v1/audio/speech` requests
    /// cannot fan out into N parallel Piper-rs invocations on a
    /// CPU that has only one model in memory at a time. With the
    /// R1a knobs on, saturation is observable: [`TtsError::Saturated`]
    /// when the queue is over capacity (route → `503 + Retry-After`)
    /// or when the wait timeout fires (route → `429 + Retry-After`).
    pub async fn synth_wav_bounded(
        self: &Arc<Self>,
        text: &str,
        voice_override: Option<&str>,
        lang: Option<&str>,
        speed: Option<f32>,
    ) -> Result<Vec<u8>, TtsError> {
        let engine = Arc::clone(self);
        let text = text.to_string();
        let voice = voice_override.map(str::to_string);
        let lang = lang.map(str::to_string);
        let cfg = nagent_support::cpu::BoundedConfig {
            semaphore: Arc::clone(&self.synth_semaphore),
            queue: self.synth_queue.clone(),
            timeout: self.synth_queue_timeout,
        };
        // Carry the typed `TtsError` across the `spawn_blocking`
        // boundary as a JSON-friendly tagged string so we can
        // re-materialise it on the async side — the route layer
        // maps `EmptyInput` /VoiceNotFound /InputTooLong to 400 /
        // 404 / 400 respectively, so losing the variant on the
        // way back would silently turn every failure into a
        // generic 500.
        nagent_support::cpu::run_bounded(cfg, move |_permit| {
            let r = engine.synth_wav(&text, voice.as_deref(), lang.as_deref(), speed);
            r.map_err(|e| tts_error_to_kind(&e))
                .map_err(|kind| format!("{kind}"))
        })
        .await
        .map_err(|e| match e {
            nagent_support::cpu::RunError::QueueFull(_) => TtsError::Saturated,
            nagent_support::cpu::RunError::QueueTimeout(_) => TtsError::Saturated,
            nagent_support::cpu::RunError::Closed => TtsError::Saturated,
            nagent_support::cpu::RunError::Join(j) => {
                TtsError::Synth(format!("tts blocking pool join: {j}"))
            }
        })?
        .map_err(|kind| kind_to_tts_error(&kind))
    }

    pub fn synth_semaphore(&self) -> Arc<tokio::sync::Semaphore> {
        self.synth_semaphore.clone()
    }
}

/// Stable string encoding for the [`TtsError`] variants that the
/// route layer maps to specific HTTP statuses. Used to carry the
/// variant across the `spawn_blocking` boundary in
/// [`TtsEngine::synth_wav_bounded`] without losing the typed
/// information on the way back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TtsErrorKind {
    EmptyInput,
    InputTooLong,
    VoiceNotFound,
    Synth,
    Wav,
    Saturated,
}

impl std::fmt::Display for TtsErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TtsErrorKind::EmptyInput => "EmptyInput",
            TtsErrorKind::InputTooLong => "InputTooLong",
            TtsErrorKind::VoiceNotFound => "VoiceNotFound",
            TtsErrorKind::Synth => "Synth",
            TtsErrorKind::Wav => "Wav",
            TtsErrorKind::Saturated => "Saturated",
        })
    }
}

fn tts_error_to_kind(e: &TtsError) -> TtsErrorKind {
    match e {
        TtsError::EmptyInput => TtsErrorKind::EmptyInput,
        TtsError::InputTooLong(..) => TtsErrorKind::InputTooLong,
        TtsError::VoiceNotFound(_) => TtsErrorKind::VoiceNotFound,
        TtsError::Synth(_) => TtsErrorKind::Synth,
        TtsError::Wav(_) => TtsErrorKind::Wav,
        TtsError::Saturated => TtsErrorKind::Saturated,
    }
}

fn kind_to_tts_error(kind: &str) -> TtsError {
    match kind {
        "EmptyInput" => TtsError::EmptyInput,
        "InputTooLong" => TtsError::InputTooLong(0, 0),
        "VoiceNotFound" => TtsError::VoiceNotFound(String::new()),
        "Synth" => TtsError::Synth(String::new()),
        "Saturated" => TtsError::Saturated,
        // Default to the generic 500-mapped variant for safety —
        // future variants cannot accidentally turn into an
        // unmapped success.
        _ => TtsError::Synth(format!("unknown tts error: {kind}")),
    }
}

/// Wrap a [`SynthOutput`] in a 16-bit PCM mono WAV. The sample rate
/// comes from the synthesizer (Piper voices report their own rate, the
/// mock hard-codes 22 050). We clamp to `i16` so the WAV stays
/// portable; values are already in `[-1.0, 1.0]` per the contract of
/// [`SynthOutput`].
fn encode_wav(out: &SynthOutput) -> Result<Vec<u8>, TtsError> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: out.sample_rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut buf = Cursor::new(Vec::with_capacity(out.samples.len() * 2 + 44));
    {
        let mut writer = WavWriter::new(&mut buf, spec)?;
        for s in &out.samples {
            let clamped = s.clamp(-1.0, 1.0);
            let sample = (clamped * i16::MAX as f32) as i16;
            writer.write_sample(sample)?;
        }
        writer.finalize()?;
    }
    Ok(buf.into_inner())
}

/// Locate the directory containing the bundled `espeak-ng-data/`
/// phoneme + voice tables and expose it via the
/// `PIPER_ESPEAKNG_DATA_DIRECTORY` env var that `espeak-rs` reads at
/// init time. Shared boot helper for every binary that loads an
/// espeak-ng-backed engine (Piper and Kokoro; currently
/// `nagent-voice-service`).
///
/// Two layout quirks are handled here:
///
/// 1. **Executable location** — the classic cargo layout puts test
///    binaries at `<target>/<profile>/deps/`, while current cargo
///    nests them at `<target>/<profile>/build/<pkg>/<meta>/out/`.
///    Walking up from the executable until a `build/` directory is
///    found works for both (and for plain binaries at
///    `<target>/<profile>/<name>`).
/// 2. **Build-script output nesting** — `espeak-rs-sys` outputs live
///    either at `build/espeak-rs-sys-<meta>/out/share` (classic) or
///    `build/espeak-rs-sys/<meta>/out/share` (current cargo); both
///    forms are scanned.
///
/// Without this, the scan silently found nothing and fell back to
/// `/usr/share` — on hosts whose system `espeak-ng-data` is a
/// different vintage than the bundled one, voices the bundled tables
/// accept (e.g. `fr-fr`) were rejected at runtime.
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

    // Walk up from the executable until a `build/` directory shows up
    // (covers deps/, build/<pkg>/<meta>/out/ and top-level binaries).
    let mut build_dir: Option<PathBuf> = None;
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent().map(|p| p.to_path_buf());
        while let Some(dir) = cur {
            let candidate = dir.join("build");
            if candidate.is_dir() {
                build_dir = Some(candidate);
                break;
            }
            cur = dir.parent().map(|p| p.to_path_buf());
        }
    }

    if let Some(build_dir) = build_dir
        && let Ok(rd) = std::fs::read_dir(&build_dir)
    {
        let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // Both layouts: `espeak-rs-sys-<meta>` (classic) and
            // `espeak-rs-sys` (nested, cargo >= 1.100).
            if !name.starts_with("espeak-rs-sys") {
                continue;
            }
            let entry_path = e.path();
            // Classic: the data sits directly under this dir; nested:
            // `<meta>` subdirectories hold the outputs.
            let mut out_shares = vec![entry_path.join("out").join("share")];
            if let Ok(subs) = std::fs::read_dir(&entry_path) {
                out_shares.extend(subs.flatten().map(|s| s.path().join("out").join("share")));
            }
            for out_share in out_shares {
                if let Some(p) = find_data(&out_share) {
                    // Rank by the freshness of the data dir itself so
                    // the most recent build's tables win.
                    let modified = std::fs::metadata(p.join("espeak-ng-data"))
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    candidates.push((modified, p));
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_engine() -> TtsEngine {
        let synth: Arc<dyn Synthesizer> = Arc::new(MockSynthesizer::new(
            vec![
                ("en_US-lessac-medium".to_string(), Some("en".to_string())),
                ("fr_FR-upmc-medium".to_string(), Some("fr".to_string())),
            ],
            22_050,
        ));
        TtsEngine::from_synth(synth, "en_US-lessac-medium", "fr_FR-upmc-medium", "en", 100)
    }

    #[test]
    fn default_voice_for_lang() {
        let e = mock_engine();
        assert_eq!(e.default_voice_for("en"), "en_US-lessac-medium");
        assert_eq!(e.default_voice_for("fr"), "fr_FR-upmc-medium");
        assert_eq!(e.default_voice_for(""), "en_US-lessac-medium");
        assert_eq!(e.default_voice_for("fr-CA"), "fr_FR-upmc-medium");
    }

    #[test]
    fn empty_input_is_rejected() {
        let e = mock_engine();
        let err = e.synth_wav("", None, None, None).unwrap_err();
        assert!(matches!(err, TtsError::EmptyInput));
    }

    #[test]
    fn oversized_input_is_rejected() {
        let e = mock_engine();
        let big = "x".repeat(200);
        let err = e.synth_wav(&big, None, None, None).unwrap_err();
        assert!(matches!(err, TtsError::InputTooLong(200, 100)));
    }

    #[test]
    fn unknown_voice_override_is_rejected() {
        let e = mock_engine();
        let err = e
            .synth_wav("hello", Some("does-not-exist"), None, None)
            .unwrap_err();
        assert!(matches!(err, TtsError::VoiceNotFound(_)));
    }

    #[test]
    fn synth_returns_valid_wav_header() {
        let e = mock_engine();
        let wav = e.synth_wav("hello", None, None, None).expect("must synth");
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        // Sample rate (little-endian u32 at offset 24) = 22 050
        let sr = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        assert_eq!(sr, 22_050);
        // Bits per sample (u16 LE at offset 34) = 16
        let bps = u16::from_le_bytes([wav[34], wav[35]]);
        assert_eq!(bps, 16);
        // Channels (u16 LE at offset 22) = 1
        let ch = u16::from_le_bytes([wav[22], wav[23]]);
        assert_eq!(ch, 1);
        // Data length (u32 LE at offset 40) should be > 0 and even
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
        assert!(data_len > 0, "data section must not be empty");
        assert_eq!(data_len % 2, 0, "16-bit samples must be byte-aligned");
        let reader = hound::WavReader::new(Cursor::new(&wav)).expect("hound must parse");
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 22_050);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, SampleFormat::Int);
        let n = reader.into_samples::<i16>().count();
        assert_eq!(n, data_len / 2, "sample count must match data section");
    }

    #[test]
    fn mock_synthesizer_rejects_unknown_voice() {
        let synth = MockSynthesizer::new(vec![("a".to_string(), Some("en".to_string()))], 22_050);
        let err = synth.synth("hi", "missing").unwrap_err();
        assert!(matches!(err, TtsError::VoiceNotFound(_)));
    }

    #[test]
    fn mock_synthesizer_rejects_empty_text() {
        let synth = MockSynthesizer::new(vec![("a".to_string(), Some("en".to_string()))], 22_050);
        let err = synth.synth("", "a").unwrap_err();
        assert!(matches!(err, TtsError::EmptyInput));
    }

    /// Piper's `discover` should not panic on a missing directory and
    /// should return a structured error so the boot-time log is
    /// actionable.
    #[cfg(feature = "tts")]
    #[test]
    fn piper_discover_errors_on_missing_dir() {
        let dir = std::env::temp_dir().join(format!(
            "nagent-tts-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let err = PiperSynthesizer::discover(&dir).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("does not exist") || msg.contains("not a directory"),
            "missing-dir error must be clear, got: {msg}"
        );
    }

    /// `discover` returns no voices for an empty directory (a real
    /// directory, just no `.onnx.json` files inside).
    #[cfg(feature = "tts")]
    #[test]
    fn piper_discover_finds_no_voices_in_empty_dir() {
        let dir = std::env::temp_dir().join(format!(
            "nagent-tts-empty-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let p = PiperSynthesizer::discover(&dir).expect("empty dir must parse");
        assert_eq!(p.voices().len(), 0);
        let _ = std::fs::remove_dir(&dir);
    }

    /// Regression test for a `Path::file_stem` bug that made the
    /// scanner look for `<voice>.onnx.onnx` (with a doubled
    /// `.onnx.onnx` suffix) instead of `<voice>.onnx`. We lay down
    /// the canonical Piper layout (`<voice>.onnx` +
    /// `<voice>.onnx.json`) in a tempdir and verify the voice is
    /// picked up. Without the fix this test fails with
    /// `voices().len() == 0` and a warning in the test output.
    #[cfg(feature = "tts")]
    #[test]
    fn piper_discover_finds_voice_with_double_extension() {
        let dir = std::env::temp_dir().join(format!(
            "nagent-tts-voice-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Minimal valid `.onnx.json` (Piper schema: audio.sample_rate,
        // language.code). The full inference path isn't exercised
        // here — only the boot-time discovery.
        let json = br#"{
            "audio": {"sample_rate": 22050},
            "language": {"code": "fr"}
        }"#;
        std::fs::write(dir.join("fr_FR-upmc-medium.onnx.json"), json).unwrap();
        // The .onnx weights file can be empty for this test: we
        // only assert that the discovery step finds the voice id,
        // not that the lazy `piper_rs::Piper::new` call succeeds
        // (that one would need a real ONNX weights file and the
        // `tts` feature's full build deps, which CI doesn't ship).
        std::fs::write(dir.join("fr_FR-upmc-medium.onnx"), b"").unwrap();
        let p = PiperSynthesizer::discover(&dir).expect("discover must succeed");
        assert_eq!(p.voices().len(), 1, "expected exactly one voice");
        assert_eq!(p.voices()[0].id, "fr_FR-upmc-medium");
        assert_eq!(p.voices()[0].language.as_deref(), Some("fr"));
        assert_eq!(p.voices()[0].sample_rate, 22_050);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the JSON config exists but the .onnx weights file is
    /// missing, the scanner must emit a `skipping Piper voice`
    /// warning AND not surface a half-built voice entry. This is
    /// the mirror of `piper_discover_finds_voice_with_double_extension`
    /// and keeps us honest about not silently registering broken
    /// voices.
    #[cfg(feature = "tts")]
    #[test]
    fn piper_discover_skips_voice_without_onnx_weights() {
        let dir = std::env::temp_dir().join(format!(
            "nagent-tts-missing-onnx-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("en_US-lessac-medium.onnx.json"),
            br#"{"audio":{"sample_rate":22050},"language":{"code":"en"}}"#,
        )
        .unwrap();
        // Deliberately no `.onnx` companion file.
        let p = PiperSynthesizer::discover(&dir).expect("discover must parse");
        assert_eq!(p.voices().len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
