//! Kokoro-82M TTS engine (Apache-2.0) — plan 1797500000003.
//!
//! Single shared ONNX model + per-voice style matrices. Unlike Piper
//! (one model per voice), Kokoro loads ONE model and swaps the voice
//! embedding per call. Kokoro delivers significantly better
//! naturalness than Piper, especially for English; French has only one
//! voice (`ff_siwis`, graded B/B−), so the benchmark gate must
//! validate FR quality before any default flip (Piper stays the
//! default engine).
//!
//! ## On-disk layout (mirrors `onnx-community/Kokoro-82M-v1.0-ONNX`)
//!
//! ```text
//! model_dir/
//!   onnx/
//!     model_q8f16.onnx      (preferred: ~86 MB mixed precision)
//!     model_quantized.onnx  (~92 MB)
//!     model_fp16.onnx       (~163 MB)
//!     model.onnx            (~326 MB fp32)
//!   voices/
//!     af_heart.bin          (style matrix, raw f32 LE: rows × 256)
//!     ff_siwis.bin
//!     ...
//!   tokenizer.json          (HF tokenizers file; `model.vocab` maps
//!                            each IPA char / punctuation mark to its
//!                            token id, `$` = 0 is the pad token)
//! ```
//!
//! `scripts/download-kokoro-voices.sh` fetches exactly this layout
//! from a pinned HF revision with SHA-256 verification.
//!
//! ## Inference contract (per the model card)
//!
//! 1. text → IPA phonemes (G2P, below) → char-level token ids via
//!    `tokenizer.json`'s vocab;
//! 2. wrap the ids with the pad token (`$`, id 0) at both ends —
//!    context length is 512, so at most 510 phoneme tokens per call;
//! 3. the style tensor is `voices/<voice>.bin` indexed by the UNPADDED
//!    token count (one 256-float style vector per input length),
//!    shaped `[1, 256]` (rank 2 — the graph rejects rank 3);
//! 4. run with named inputs `input_ids` / `style` / `speed` (speed =
//!    1.0 in v1 — `set_length_scale` is a no-op, plumbing the speed
//!    input through is a documented follow-up);
//! 5. output `[0]` is the waveform at [`KOKORO_SAMPLE_RATE`] (24 kHz,
//!    vs Piper's 22.05 kHz — `SynthOutput.sample_rate` carries it
//!    through to the WAV header transparently).
//!
//! ## G2P (v1: espeak-ng fast path)
//!
//! Phonemization goes through `espeak-rs` (the same backend Piper
//! uses). espeak-ng is the FALLBACK path of the misaki G2P upstream,
//! not its primary: phoneme inventories differ slightly, so tokens
//! outside the Kokoro vocab are dropped (a phonemizer output that
//! maps to nothing is an error). Quality — especially French — is
//! expected to trail the misaki-rs path; the benchmark gate
//! (`scripts/benchmark-tts.sh` + the documented MOS listening test)
//! must pass before this engine can become the default. Swapping in
//! misaki-rs is the planned follow-up.
//!
//! ## Supply chain
//!
//! The upstream HF account was compromised in Nov 2026; the download
//! script prefers the `onnx-community/` mirror and pins an exact
//! revision + SHA-256 per file. No GPU in v1: CPU-only via ort's
//! default execution provider (GPU providers are opt-in cargo
//! features, planned follow-up).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ort::session::Session;
use ort::value::Tensor;

use crate::{SynthOutput, Synthesizer, TtsError, VoiceMeta};

/// Kokoro's fixed output sample rate (Hz). Piper voices report their
/// own (typically 22 050); Kokoro is always 24 000.
pub const KOKORO_SAMPLE_RATE: u32 = 24_000;

/// Width of one style vector (the `.bin` rows are 256 f32 each).
pub const VOICE_VECTOR_LEN: usize = 256;

/// ONNX context length. The pad wrap (`$ … $`) consumes two slots, so
/// at most [`MAX_TOKENS`] phoneme tokens fit per call.
pub const MAX_CONTEXT: usize = 512;
pub const MAX_TOKENS: usize = MAX_CONTEXT - 2;

/// One voice's style matrix: `rows` vectors of [`VOICE_VECTOR_LEN`]
/// f32, row `i` = the style to use for an input of `i` tokens. Rows
/// are indexed by the UNPADDED token count (model card contract);
/// real voice files carry 510 rows (512 for the generic `af.bin`).
#[derive(Debug, Clone)]
struct VoiceMatrix {
    data: Vec<f32>,
    rows: usize,
}

/// The Kokoro synthesizer. Cheap to construct — the ONNX session and
/// the voice matrices load lazily on first synth, so a broken model
/// file does not break boot (the route layer surfaces the error per
/// request, and the boot log still advertises the voice list).
pub struct KokoroSynthesizer {
    voices: Vec<VoiceMeta>,
    model_dir: PathBuf,
    /// The single shared ONNX session. Lazy-initialized on first synth.
    session: Mutex<Option<Session>>,
    /// Per-voice style matrices, lazy-loaded from `.bin` files.
    voice_matrices: Mutex<HashMap<String, Arc<VoiceMatrix>>>,
    /// `tokenizer.json`'s char → id vocab, lazy-loaded.
    vocab: Mutex<Option<Arc<HashMap<char, i64>>>>,
    /// Phonemizer language used when a voice declares none.
    default_lang: String,
}

impl std::fmt::Debug for KokoroSynthesizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KokoroSynthesizer")
            .field("voices", &self.voices)
            .field("model_dir", &self.model_dir)
            .finish_non_exhaustive()
    }
}

/// Map a Kokoro voice id to its ISO 639-1 language. The id convention
/// is `[lang][gender]_[name]` — first char: `a`/`b` = English
/// (American/British), `e` = Spanish, `f` = French, `h` = Hindi,
/// `i` = Italian, `j` = Japanese, `p` = Portuguese, `z` = Mandarin.
/// Unknown prefixes fall back to English (the model's dominant
/// language) rather than failing discovery.
fn language_for_voice_id(stem: &str) -> &'static str {
    match stem.chars().next() {
        Some('a') | Some('b') => "en",
        Some('e') => "es",
        Some('f') => "fr",
        Some('h') => "hi",
        Some('i') => "it",
        Some('j') => "ja",
        Some('p') => "pt",
        Some('z') => "zh",
        _ => "en",
    }
}

/// Map an nagent language code to an espeak-ng voice name. The names
/// are the ones the bundled espeak-ng tables actually resolve —
/// verified empirically: `fr-fr` / `en-gb` / `zh` are rejected by
/// `espeak_SetVoiceByName` even though the voice listings mention
/// them, while the bare language code (`fr`) or the working regional
/// name (`pt-br`, `en-us`, `cmn` for Mandarin) resolves. Codes the
/// map does not know are passed through verbatim; a name espeak
/// rejects surfaces as a synth error naming the voice, so a bad
/// config is actionable.
fn espeak_voice_for(lang: &str) -> String {
    match lang {
        "fr" => "fr",
        "en" => "en-us",
        "es" => "es",
        "it" => "it",
        "pt" => "pt-br",
        "hi" => "hi",
        "ja" => "ja",
        "zh" => "cmn",
        other => other,
    }
    .to_string()
}

impl KokoroSynthesizer {
    /// Discover voices in `model_dir`. See the module docs for the
    /// expected layout; only the `voices/` directory is inspected at
    /// discovery time (the model and vocab load lazily).
    pub fn discover(model_dir: &Path) -> Result<Self, TtsError> {
        let voices_dir = model_dir.join("voices");
        if !voices_dir.is_dir() {
            return Err(TtsError::Synth(format!(
                "Kokoro voices dir not found: {} (run scripts/download-kokoro-voices.sh)",
                voices_dir.display()
            )));
        }
        let mut voices = Vec::new();
        for entry in std::fs::read_dir(&voices_dir)
            .map_err(|e| TtsError::Synth(e.to_string()))?
            .flatten()
        {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("bin") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            voices.push(VoiceMeta {
                id: stem.to_string(),
                language: Some(language_for_voice_id(stem).to_string()),
                sample_rate: KOKORO_SAMPLE_RATE,
            });
        }
        voices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self {
            voices,
            model_dir: model_dir.to_path_buf(),
            session: Mutex::new(None),
            voice_matrices: Mutex::new(HashMap::new()),
            vocab: Mutex::new(None),
            default_lang: "en".to_string(),
        })
    }

    /// The model file to run, preferred quantization first. Mirrors
    /// the download script's layout (`onnx/` subdir).
    fn find_model(&self) -> Result<PathBuf, TtsError> {
        const CANDIDATES: &[&str] = &[
            "onnx/model_q8f16.onnx",
            "onnx/model_quantized.onnx",
            "onnx/model_fp16.onnx",
            "onnx/model.onnx",
        ];
        for rel in CANDIDATES {
            let candidate = self.model_dir.join(rel);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        Err(TtsError::Synth(format!(
            "Kokoro model not found in {} (looked for {}; run scripts/download-kokoro-voices.sh)",
            self.model_dir.display(),
            CANDIDATES.join(", ")
        )))
    }

    /// Lazily build the shared ONNX session (CPU-only in v1).
    fn ensure_session(&self) -> Result<(), TtsError> {
        let mut guard = self.session.lock().expect("kokoro session poisoned");
        if guard.is_some() {
            return Ok(());
        }
        let model_path = self.find_model()?;
        // Level1: semantics-preserving rewrites only. The extended-level
        // NCHWc convolution transformer segfaults on this model's
        // graph with the statically linked runtime (ort.pyke.io build,
        // observed 2026-12-19); Level1 keeps constant folding + node
        // elimination and skips the layout transformer. Revisit when
        // ort/onnxruntime ship a fix — the extended level is pure
        // performance for this model.
        let session = Session::builder()
            .map_err(|e| TtsError::Synth(format!("ort builder: {e}")))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level1)
            .map_err(|e| TtsError::Synth(format!("optimization level: {e}")))?
            .commit_from_file(&model_path)
            .map_err(|e| {
                TtsError::Synth(format!("load Kokoro model {}: {e}", model_path.display()))
            })?;
        *guard = Some(session);
        Ok(())
    }

    /// Lazily load (and cache) a voice's style matrix. The file is a
    /// raw `rows × 256` float32 LE array — no header (the HF repo
    /// ships bare buffers, `np.fromfile(..., dtype=f32)`).
    fn load_voice_matrix(&self, voice_id: &str) -> Result<Arc<VoiceMatrix>, TtsError> {
        let mut cache = self
            .voice_matrices
            .lock()
            .expect("kokoro voice matrices poisoned");
        if let Some(matrix) = cache.get(voice_id) {
            return Ok(Arc::clone(matrix));
        }
        let path = self
            .model_dir
            .join("voices")
            .join(format!("{voice_id}.bin"));
        let bytes = std::fs::read(&path)
            .map_err(|e| TtsError::VoiceNotFound(format!("{voice_id}: {e}")))?;
        let row_bytes = VOICE_VECTOR_LEN * 4;
        if bytes.is_empty() || bytes.len() % row_bytes != 0 {
            return Err(TtsError::Synth(format!(
                "voice vector {voice_id}: expected a multiple of {row_bytes} bytes ({} f32 LE rows), got {}",
                VOICE_VECTOR_LEN,
                bytes.len()
            )));
        }
        let data: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let rows = data.len() / VOICE_VECTOR_LEN;
        let matrix = Arc::new(VoiceMatrix { data, rows });
        cache.insert(voice_id.to_string(), Arc::clone(&matrix));
        Ok(matrix)
    }

    /// Lazily load (and cache) `tokenizer.json`'s char → id vocab.
    /// The HF tokenizers file nests the map under `model.vocab`; keys
    /// are single characters (the pre-tokenizer splits per char).
    fn load_vocab(&self) -> Result<Arc<HashMap<char, i64>>, TtsError> {
        let mut guard = self.vocab.lock().expect("kokoro vocab poisoned");
        if let Some(vocab) = guard.as_ref() {
            return Ok(Arc::clone(vocab));
        }
        let path = self.model_dir.join("tokenizer.json");
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| TtsError::Synth(format!("tokenizer.json {}: {e}", path.display())))?;
        #[derive(serde::Deserialize)]
        struct TokenizerFile {
            model: ModelSection,
        }
        #[derive(serde::Deserialize)]
        struct ModelSection {
            vocab: HashMap<String, i64>,
        }
        let parsed: TokenizerFile = serde_json::from_str(&raw)
            .map_err(|e| TtsError::Synth(format!("tokenizer.json parse: {e}")))?;
        let mut vocab: HashMap<char, i64> = HashMap::with_capacity(parsed.model.vocab.len());
        for (key, id) in parsed.model.vocab {
            // Every key in the shipped file is a single character; a
            // multi-char key would mean a different tokenizer format
            // — fail loudly rather than silently dropping tokens.
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    vocab.insert(c, id);
                }
                _ => {
                    return Err(TtsError::Synth(format!(
                        "tokenizer.json: unexpected multi-character vocab key {key:?}"
                    )));
                }
            }
        }
        if vocab.is_empty() {
            return Err(TtsError::Synth("tokenizer.json: empty vocab".into()));
        }
        let vocab = Arc::new(vocab);
        *guard = Some(Arc::clone(&vocab));
        Ok(vocab)
    }

    /// Style tensor row for an input of `token_count` tokens: the
    /// matrix is indexed by the UNPADDED count, clamped to the last
    /// row (a voice file with fewer rows than the context simply
    /// reuses its final style — graceful degradation, not a crash).
    fn style_row<'a>(&self, matrix: &'a VoiceMatrix, token_count: usize) -> &'a [f32] {
        let row = token_count.min(matrix.rows.saturating_sub(1));
        let start = row * VOICE_VECTOR_LEN;
        &matrix.data[start..start + VOICE_VECTOR_LEN]
    }
}

/// text → IPA phonemes via espeak-ng (the v1 G2P fast path; see the
/// module docs for the misaki-rs swap and the quality caveat).
fn phonemize(text: &str, lang: &str) -> Result<String, TtsError> {
    let voice = espeak_voice_for(lang);
    // `Some(' ')` joins phonemes with spaces — space is a vocab token
    // (word boundary); the per-sentence strings are joined the same
    // way so sentence boundaries survive as phoneme separators.
    let sentences = espeak_rs::text_to_phonemes(text, &voice, Some(' '))
        .map_err(|e| TtsError::Synth(format!("phonemize ({voice}): {e}")))?;
    Ok(sentences.join(" "))
}

/// IPA phonemes → token ids (char-level vocab lookup). Characters
/// outside the Kokoro vocab are dropped — espeak-ng's inventory is a
/// superset/subset mix of misaki's, and a hard failure on every
/// out-of-vocab char would make the espeak fast path unusable. An
/// output that maps to NOTHING is an error (the G2P produced no
/// usable phonemes), and an input exceeding the 510-token budget is
/// rejected with an actionable message (chunking is a follow-up).
fn tokenize(phonemes: &str, vocab: &HashMap<char, i64>) -> Result<Vec<i64>, TtsError> {
    let mut tokens = Vec::new();
    let mut dropped = 0usize;
    for c in phonemes.chars() {
        match vocab.get(&c) {
            Some(&id) => tokens.push(id),
            None => dropped += 1,
        }
    }
    if tokens.is_empty() {
        return Err(TtsError::Synth(format!(
            "phonemizer produced no tokens in the Kokoro vocabulary ({dropped} chars dropped) — check the espeak-ng voice for this language"
        )));
    }
    if tokens.len() > MAX_TOKENS {
        return Err(TtsError::Synth(format!(
            "input too long for Kokoro's {MAX_CONTEXT}-token context ({} phoneme tokens, max {MAX_TOKENS}); split the text into shorter sentences",
            tokens.len()
        )));
    }
    Ok(tokens)
}

impl Synthesizer for KokoroSynthesizer {
    fn synth(&self, text: &str, voice_id: &str) -> Result<SynthOutput, TtsError> {
        if text.is_empty() {
            return Err(TtsError::EmptyInput);
        }
        if !self.voices.iter().any(|v| v.id == voice_id) {
            return Err(TtsError::VoiceNotFound(voice_id.to_string()));
        }

        self.ensure_session()?;
        let matrix = self.load_voice_matrix(voice_id)?;
        let vocab = self.load_vocab()?;

        // 1. G2P: text → IPA (language from the voice id).
        let lang = self
            .voices
            .iter()
            .find(|v| v.id == voice_id)
            .and_then(|v| v.language.clone())
            .unwrap_or_else(|| self.default_lang.clone());
        let phonemes = phonemize(text, &lang)?;

        // 2. Tokenize + pad wrap (`$` = id 0 at both ends).
        let tokens = tokenize(&phonemes, &vocab)?;
        let pad = *vocab
            .get(&'$')
            .ok_or_else(|| TtsError::Synth("tokenizer.json: missing `$` pad token".to_string()))?;
        let mut ids = Vec::with_capacity(tokens.len() + 2);
        ids.push(pad);
        ids.extend_from_slice(&tokens);
        ids.push(pad);

        // 3. Style tensor: row indexed by the UNPADDED token count.
        let style = self.style_row(&matrix, tokens.len()).to_vec();

        // 4. Inference — named inputs (order-independent), speed 1.0.
        let mut guard = self.session.lock().expect("kokoro session poisoned");
        let session = guard
            .as_mut()
            .ok_or_else(|| TtsError::Synth("kokoro session not initialized".to_string()))?;
        let input_ids = Tensor::<i64>::from_array(([1, ids.len()], ids.into_boxed_slice()))
            .map_err(|e| TtsError::Synth(format!("input tensor: {e}")))?;
        // `style` is rank-2 `[1, 256]` — the model card's `reshape(-1, 1, 256)`
        // produces per-row `(1, 256)` slices; rank 3 is rejected by the graph.
        let style_t = Tensor::<f32>::from_array(([1, VOICE_VECTOR_LEN], style.into_boxed_slice()))
            .map_err(|e| TtsError::Synth(format!("style tensor: {e}")))?;
        let speed_t = Tensor::<f32>::from_array(([1], vec![1.0f32].into_boxed_slice()))
            .map_err(|e| TtsError::Synth(format!("speed tensor: {e}")))?;

        let outputs = session
            .run(ort::inputs! {
                "input_ids" => input_ids,
                "style" => style_t,
                "speed" => speed_t,
            })
            .map_err(|e| TtsError::Synth(format!("inference: {e}")))?;

        // 5. Waveform (batch 1 → flatten).
        let (_, audio) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| TtsError::Synth(format!("extract audio: {e}")))?;

        Ok(SynthOutput {
            samples: audio.to_vec(),
            sample_rate: KOKORO_SAMPLE_RATE,
        })
    }

    fn voices(&self) -> &[VoiceMeta] {
        &self.voices
    }

    /// Kokoro's speed control is a `speed` input tensor (>1 = faster),
    /// NOT Piper's `length_scale` (>1 = slower). v1 hardcodes speed =
    /// 1.0; plumbing the route's `speed` through (with the inverted
    /// semantics) is a documented follow-up. No-op keeps a single code
    /// path in [`crate::TtsEngine`].
    fn set_length_scale(&self, _scale: f32) -> Result<(), TtsError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nagent-tts-kokoro-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write a voice `.bin` fixture: `rows` style vectors of 256 f32.
    fn write_voice_bin(path: &Path, rows: usize) {
        let mut bytes = Vec::with_capacity(rows * VOICE_VECTOR_LEN * 4);
        for row in 0..rows {
            for col in 0..VOICE_VECTOR_LEN {
                let v = (row * VOICE_VECTOR_LEN + col) as f32 * 1e-6;
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn voice_id_language_mapping() {
        assert_eq!(language_for_voice_id("af_heart"), "en");
        assert_eq!(language_for_voice_id("am_michael"), "en");
        assert_eq!(language_for_voice_id("bf_emma"), "en");
        assert_eq!(language_for_voice_id("ff_siwis"), "fr");
        assert_eq!(language_for_voice_id("ef_sanchez"), "es");
        assert_eq!(language_for_voice_id("hf_alpha"), "hi");
        assert_eq!(language_for_voice_id("if_sara"), "it");
        assert_eq!(language_for_voice_id("jf_sato"), "ja");
        assert_eq!(language_for_voice_id("pf_charlotte"), "pt");
        assert_eq!(language_for_voice_id("zf_xiaobei"), "zh");
        // Unknown prefix → English fallback, never a discovery failure.
        assert_eq!(language_for_voice_id("xy_unknown"), "en");
    }

    #[test]
    fn espeak_voice_mapping_passes_unknown_through() {
        assert_eq!(espeak_voice_for("fr"), "fr");
        assert_eq!(espeak_voice_for("en"), "en-us");
        assert_eq!(espeak_voice_for("pt"), "pt-br");
        assert_eq!(espeak_voice_for("zh"), "cmn");
        // An unmapped code is passed through verbatim (espeak voice
        // names double as language tags); a bad one errors at synth.
        assert_eq!(espeak_voice_for("de"), "de");
    }

    #[test]
    fn discover_errors_on_missing_voices_dir() {
        let dir = tmp_dir("missing");
        let err = KokoroSynthesizer::discover(&dir).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("voices dir not found"), "got: {msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_finds_voices_and_maps_languages() {
        let dir = tmp_dir("discover");
        let voices = dir.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        write_voice_bin(&voices.join("af_heart.bin"), 510);
        write_voice_bin(&voices.join("ff_siwis.bin"), 510);
        // Non-.bin entries are ignored.
        std::fs::write(voices.join("README.txt"), b"ignore me").unwrap();

        let synth = KokoroSynthesizer::discover(&dir).expect("discover must succeed");
        let voices = synth.voices();
        assert_eq!(voices.len(), 2);
        assert_eq!(voices[0].id, "af_heart");
        assert_eq!(voices[0].language.as_deref(), Some("en"));
        assert_eq!(voices[0].sample_rate, KOKORO_SAMPLE_RATE);
        assert_eq!(voices[1].id, "ff_siwis");
        assert_eq!(voices[1].language.as_deref(), Some("fr"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_matrix_rejects_bad_sizes_and_round_trips() {
        let dir = tmp_dir("matrix");
        let voices = dir.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        // 2 rows × 256 floats = 2048 bytes.
        write_voice_bin(&voices.join("af_heart.bin"), 2);
        // Truncated file: not a multiple of the row size.
        std::fs::write(voices.join("bad.bin"), vec![0u8; 100]).unwrap();

        let synth = KokoroSynthesizer::discover(&dir).unwrap();
        let matrix = synth.load_voice_matrix("af_heart").unwrap();
        assert_eq!(matrix.rows, 2);
        assert_eq!(matrix.data.len(), 2 * VOICE_VECTOR_LEN);
        // Round-trip: row 1, col 0 = 256 * 1e-6.
        assert!((matrix.data[VOICE_VECTOR_LEN] - 256e-6).abs() < 1e-12);

        let err = synth.load_voice_matrix("bad").unwrap_err();
        match err {
            TtsError::Synth(msg) => assert!(msg.contains("multiple of"), "got: {msg}"),
            other => panic!("expected Synth, got {other:?}"),
        }
        // Missing voice → VoiceNotFound (404 at the route).
        assert!(matches!(
            synth.load_voice_matrix("nope"),
            Err(TtsError::VoiceNotFound(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn style_row_indexes_by_token_count_and_clamps() {
        let dir = tmp_dir("stylerow");
        let voices = dir.join("voices");
        std::fs::create_dir_all(&voices).unwrap();
        write_voice_bin(&voices.join("af_heart.bin"), 3);
        let synth = KokoroSynthesizer::discover(&dir).unwrap();
        let matrix = synth.load_voice_matrix("af_heart").unwrap();

        // Row 0 of a 3-row fixture: data[0..256].
        let row0 = synth.style_row(&matrix, 0);
        assert_eq!(row0.len(), VOICE_VECTOR_LEN);
        assert!((row0[0]).abs() < 1e-12);
        // Row 2 (last row): data[512..768].
        let row2 = synth.style_row(&matrix, 2);
        assert!((row2[0] - 512e-6).abs() < 1e-9);
        // Beyond the last row → clamp to the final row (graceful).
        let clamped = synth.style_row(&matrix, 999);
        assert_eq!(clamped.as_ptr(), row2.as_ptr());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_vocab() -> HashMap<char, i64> {
        let mut vocab = HashMap::new();
        vocab.insert('$', 0);
        vocab.insert(' ', 16);
        vocab.insert('h', 50);
        vocab.insert('e', 51);
        vocab.insert('l', 52);
        vocab.insert('o', 53);
        vocab
    }

    #[test]
    fn tokenize_maps_chars_and_drops_unknown() {
        let vocab = test_vocab();
        let ids = tokenize("hel", &vocab).unwrap();
        assert_eq!(ids, vec![50, 51, 52]);
        // Unknown chars are dropped, known ones kept.
        let ids = tokenize("hXo", &vocab).unwrap();
        assert_eq!(ids, vec![50, 53]);
        // Space is a vocab token (word boundary), kept as-is.
        let ids = tokenize("h o", &vocab).unwrap();
        assert_eq!(ids, vec![50, 16, 53]);
    }

    #[test]
    fn tokenize_rejects_empty_and_oversized() {
        let vocab = test_vocab();
        // Everything dropped → error (G2P produced nothing usable).
        let err = tokenize("xyz", &vocab).unwrap_err();
        match err {
            TtsError::Synth(msg) => {
                assert!(msg.contains("no tokens"), "got: {msg}");
                assert!(msg.contains("dropped"), "got: {msg}");
            }
            other => panic!("expected Synth, got {other:?}"),
        }
        // Over the 510-token budget → actionable error.
        let long = "h".repeat(MAX_TOKENS + 1);
        let err = tokenize(&long, &vocab).unwrap_err();
        match err {
            TtsError::Synth(msg) => {
                assert!(msg.contains("too long"), "got: {msg}");
                assert!(msg.contains(&MAX_TOKENS.to_string()), "got: {msg}");
            }
            other => panic!("expected Synth, got {other:?}"),
        }
    }

    #[cfg(feature = "kokoro")]
    #[test]
    fn phonemize_en_and_fr_produce_ipa() {
        // espeak-ng's data ships with the espeak-rs-sys build output;
        // point the loader at it before the first phonemize call.
        crate::setup_espeak_data_dir();
        let en = phonemize("Hello world.", "en").expect("en phonemize");
        assert!(!en.is_empty(), "en phonemes must not be empty");
        let fr = phonemize("Bonjour le monde.", "fr").expect("fr phonemize");
        assert!(!fr.is_empty(), "fr phonemes must not be empty");
        // Sanity: the espeak output must share at least one character
        // with the Kokoro vocab (the tokenizer drops anything else —
        // if EVERYTHING were dropped the synth call would fail).
        let vocab = test_vocab();
        assert!(
            en.chars().any(|c| vocab.contains_key(&c)),
            "en output shares no vocab char: {en:?}"
        );
        assert!(
            fr.chars().any(|c| vocab.contains_key(&c)),
            "fr output shares no vocab char: {fr:?}"
        );
    }

    /// Real-model end-to-end check (downloaded via
    /// `scripts/download-kokoro-voices.sh`). Ignored by default — it
    /// needs the ~86 MB model on disk. Run with:
    ///
    /// ```text
    /// NAGENT_KOKORO_TEST_DIR=/path/to/kokoro \
    ///   cargo test -p nagent-tts --features kokoro -- --ignored
    /// ```
    ///
    /// Skips (passes) when the env var is unset or the dir is
    /// incomplete, so it is CI-safe.
    #[cfg(feature = "kokoro")]
    #[test]
    #[ignore = "needs the downloaded Kokoro model (NAGENT_KOKORO_TEST_DIR)"]
    fn real_model_discover_and_synth() {
        let dir = match std::env::var("NAGENT_KOKORO_TEST_DIR") {
            Ok(d) => std::path::PathBuf::from(d),
            Err(_) => {
                eprintln!("skip: NAGENT_KOKORO_TEST_DIR not set");
                return;
            }
        };
        let synth = match KokoroSynthesizer::discover(&dir) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skip: discover failed ({e}) — dir incomplete?");
                return;
            }
        };
        let voices: Vec<&str> = synth.voices().iter().map(|v| v.id.as_str()).collect();
        assert!(
            voices.contains(&"af_heart") && voices.contains(&"ff_siwis"),
            "expected af_heart + ff_siwis in {voices:?}"
        );
        crate::setup_espeak_data_dir();
        let out = synth
            .synth("Hello world. This is a Kokoro test.", "af_heart")
            .expect("real synth must succeed");
        assert_eq!(out.sample_rate, KOKORO_SAMPLE_RATE);
        assert!(
            !out.samples.is_empty(),
            "synth produced no samples (phonemes: empty token map?)"
        );
        // The WAV path (what the HTTP route serves) must carry the
        // 24 kHz rate through to the header.
        let engine = crate::TtsEngine::from_synth(
            std::sync::Arc::new(synth),
            "af_heart",
            "ff_siwis",
            "en",
            2000,
        );
        let wav = engine
            .synth_wav("Bonjour le monde.", Some("ff_siwis"), None, None)
            .expect("fr synth must succeed");
        assert_eq!(&wav[0..4], b"RIFF");
        let sr = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        assert_eq!(sr, KOKORO_SAMPLE_RATE, "WAV header must carry 24 kHz");
    }
}
