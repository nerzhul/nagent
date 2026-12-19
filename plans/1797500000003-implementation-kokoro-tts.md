# Implementation plan — Kokoro TTS engine

Step-by-step implementation guide. Follow the existing code patterns
exactly. Each step lists the files to modify and the acceptance
criteria. Run `cargo fmt`, `cargo build --all-targets`, `cargo clippy`,
`cargo test`, and `cargo audit` before considering the work done
(AGENTS.md §2).

---

## Goal

Add Kokoro-82M as a TTS engine option alongside Piper. Kokoro delivers
significantly better naturalness than Piper, especially for English.
French has only one voice (`ff_siwis`, graded B/B−) — the benchmark
gate must validate FR quality before flipping any default.

## Design decisions (from consolidated plan §3.3)

- **Engine enum**: `TtsSection` gains `engine = "piper" | "kokoro"`.
  Piper stays the default; Kokoro is opt-in via config.
- **Synthesizer trait**: `KokoroSynthesizer` implements the existing
  `Synthesizer` trait in `nagent-tts` — same interface as
  `PiperSynthesizer`, swappable at construction time.
- **G2P**: `misaki-rs` (pure Rust port of misaki) for phonemization.
  This is a NEW dependency — it does not exist yet. See Step 2.
- **Inference**: `ort` (ONNX Runtime Rust bindings) for running the
  Kokoro ONNX model. Also a NEW dependency. See Step 3.
- **Model format**: single shared ONNX model (~327 MB fp32 / ~86 MB
  q8) + per-voice `.bin` files (~1 KB each, 256-float style vectors).
  Unlike Piper (one model per voice), Kokoro loads ONE model and
  swaps voice embeddings.
- **Sample rate**: Kokoro outputs 24 kHz (vs Piper's 22.05 kHz). The
  `SynthOutput.sample_rate` field handles this transparently.
- **Supply chain**: pin exact HF revision + verify SHA-256 in the
  download script. Prefer `onnx-community/` mirror (upstream HF
  account was compromised).
- **No GPU in v1**: CPU-only via `ort` default execution provider.
  GPU features (`ort/cuda`, etc.) can be added later as opt-in
  cargo features.

---

## Step 1: Add dependencies

### Files

- `crates/nagent-tts/Cargo.toml`
- `Cargo.toml` (workspace root) — add workspace deps if needed

### Changes

Add to `crates/nagent-tts/Cargo.toml`:

```toml
[features]
tts = ["dep:piper-rs"]
kokoro = ["dep:ort", "dep:misaki-rs", "dep:ndarray"]

[dependencies]
# existing deps stay as-is...
piper-rs = { version = "0.2", optional = true }

# Kokoro engine (opt-in via `kokoro` feature)
ort = { version = "2.0.0-rc.9", optional = true }
misaki-rs = { version = "0.1", optional = true }  # check crates.io for latest
ndarray = { version = "0.16", optional = true }
```

**IMPORTANT**: `misaki-rs` may not exist on crates.io yet. If it
doesn't, you have two options:

**Option A** (preferred): Create `misaki-rs` as a new workspace crate
at `crates/misaki-rs/` — a pure Rust port of the misaki French/English
G2P. This is a significant sub-project (see Step 2 below).

**Option B** (fallback): Use `espeak-rs` (already a transitive dep via
`piper-rs`) for phonemization. Quality will be lower than misaki
(espeak is the fallback path in misaki, not the primary). This gets
Kokoro working end-to-end faster but with lower quality, especially
for French. Document the tradeoff.

For the initial implementation, **Option B is acceptable** to validate
the pipeline end-to-end. Swap to Option A (misaki-rs) before the
benchmark gate.

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `cargo build --all-targets --features nagent-tts/kokoro` passes

---

## Step 2: G2P — phonemizer for Kokoro

Kokoro needs text → phonemes (IPA) before inference. The phonemizer
is language-dependent.

### Option B (fast path): espeak-ng via `espeak-rs`

`piper-rs` already depends on `espeak-rs`. Expose it for Kokoro:

```rust
// In kokoro.rs
#[cfg(feature = "kokoro")]
fn phonemize(text: &str, lang: &str) -> Result<String, TtsError> {
    // Map nagent lang codes to espeak voice names
    let voice = match lang {
        "fr" => "fr-fr",
        "en" => "en-us",
        other => other,
    };
    espeak_rs::text_to_phonemes(text, voice, /* ipa */ true)
        .map_err(|e| TtsError::Synth(format!("phonemize: {e}")))
}
```

**Known limitation**: espeak-ng French phonemization is lower quality
than misaki[fr]. The benchmark gate will likely fail for FR with this
approach. That's expected — this is the fast path to validate the
pipeline.

### Option A (quality path): misaki-rs

Create `crates/misaki-rs/` as a new workspace crate. Scope for v1:

- English: dictionary lookup (CMU dict) + letter-to-sound rules
- French: dictionary lookup + liaison/elision rules
- Output: IPA phoneme string matching Kokoro's vocabulary

This is a **M–L sub-project** on its own. Do NOT block the initial
Kokoro integration on it — ship with espeak first, swap later.

### Acceptance

- [ ] `phonemize("hello", "en")` returns IPA string
- [ ] `phonemize("bonjour", "fr")` returns IPA string
- [ ] Unit tests for both languages

---

## Step 3: `KokoroSynthesizer` — the engine

### Files

- `crates/nagent-tts/src/kokoro.rs` (new)
- `crates/nagent-tts/src/lib.rs` — add `#[cfg(feature = "kokoro")] pub mod kokoro;`

### Structure

```rust
//! Kokoro-82M TTS engine (Apache-2.0).
//!
//! Single shared ONNX model + per-voice style vectors (.bin files).
//! Unlike Piper (one model per voice), Kokoro loads ONE model and
//! swaps the 256-float voice embedding per call.

#[cfg(feature = "kokoro")]
use std::collections::HashMap;
#[cfg(feature = "kokoro")]
use std::path::{Path, PathBuf};
#[cfg(feature = "kokoro")]
use std::sync::Mutex;

use crate::{SynthOutput, Synthesizer, TtsError, VoiceMeta};

#[cfg(feature = "kokoro")]
pub struct KokoroSynthesizer {
    voices: Vec<VoiceMeta>,
    model_dir: PathBuf,
    /// The single shared ONNX session. Lazy-initialized on first synth.
    session: Mutex<Option<ort::Session>>,
    /// Per-voice style vectors, lazy-loaded from .bin files.
    voice_vectors: Mutex<HashMap<String, Vec<f32>>>,
    /// Phonemizer language mapping.
    default_lang: String,
}

#[cfg(feature = "kokoro")]
impl KokoroSynthesizer {
    /// Discover voices in `model_dir`. Kokoro layout:
    ///   model_dir/
    ///     kokoro.onnx          (or kokoro-q8.onnx)
    ///     voices/
    ///       af_heart.bin
    ///       af_bella.bin
    ///       ff_siwis.bin
    ///       ...
    ///     vocab.json           (phoneme → token id mapping)
    pub fn discover(model_dir: &Path) -> Result<Self, TtsError> {
        let voices_dir = model_dir.join("voices");
        if !voices_dir.is_dir() {
            return Err(TtsError::Synth(format!(
                "Kokoro voices dir not found: {}",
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
            // Voice id convention: [lang][gender]_[name]
            // e.g. af_heart = American Female "Heart"
            //      ff_siwis = French Female "Siwis"
            let lang = stem.chars().next().map(|c| match c {
                'a' => "en".to_string(), // American English
                'b' => "en".to_string(), // British English
                'e' => "es".to_string(),
                'f' => "fr".to_string(),
                'h' => "hi".to_string(),
                'i' => "it".to_string(),
                'j' => "ja".to_string(),
                'p' => "pt".to_string(),
                'z' => "zh".to_string(),
                _ => "en".to_string(),
            });
            voices.push(VoiceMeta {
                id: stem.to_string(),
                language: lang,
                sample_rate: 24_000, // Kokoro fixed output rate
            });
        }
        voices.sort_by(|a, b| a.id.cmp(&b.id));

        Ok(Self {
            voices,
            model_dir: model_dir.to_path_buf(),
            session: Mutex::new(None),
            voice_vectors: Mutex::new(HashMap::new()),
            default_lang: "en".to_string(),
        })
    }

    fn ensure_session(&self) -> Result<(), TtsError> {
        let mut guard = self.session.lock().expect("kokoro session poisoned");
        if guard.is_some() {
            return Ok(());
        }
        // Try q8 first (smaller), fall back to fp32
        let model_path = {
            let q8 = self.model_dir.join("kokoro-q8.onnx");
            let fp32 = self.model_dir.join("kokoro.onnx");
            if q8.exists() { q8 } else { fp32 }
        };
        if !model_path.exists() {
            return Err(TtsError::Synth(format!(
                "Kokoro model not found: {} (run scripts/download-kokoro-voices.sh)",
                model_path.display()
            )));
        }
        let session = ort::Session::builder()
            .map_err(|e| TtsError::Synth(format!("ort builder: {e}")))?
            .with_model_from_file(&model_path)
            .map_err(|e| TtsError::Synth(format!("load model: {e}")))?;
        *guard = Some(session);
        Ok(())
    }

    fn load_voice_vector(&self, voice_id: &str) -> Result<Vec<f32>, TtsError> {
        let mut cache = self.voice_vectors.lock().expect("kokoro voices poisoned");
        if let Some(v) = cache.get(voice_id) {
            return Ok(v.clone());
        }
        let path = self.model_dir.join("voices").join(format!("{voice_id}.bin"));
        let bytes = std::fs::read(&path)
            .map_err(|e| TtsError::VoiceNotFound(format!("{voice_id}: {e}")))?;
        // 256 float32 LE values
        if bytes.len() != 256 * 4 {
            return Err(TtsError::Synth(format!(
                "voice vector {voice_id}: expected 1024 bytes, got {}",
                bytes.len()
            )));
        }
        let vector: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        cache.insert(voice_id.to_string(), vector.clone());
        Ok(vector)
    }
}

#[cfg(feature = "kokoro")]
impl Synthesizer for KokoroSynthesizer {
    fn synth(&self, text: &str, voice_id: &str) -> Result<SynthOutput, TtsError> {
        if text.is_empty() {
            return Err(TtsError::EmptyInput);
        }
        if !self.voices.iter().any(|v| v.id == voice_id) {
            return Err(TtsError::VoiceNotFound(voice_id.to_string()));
        }

        self.ensure_session()?;
        let voice_vector = self.load_voice_vector(voice_id)?;

        // 1. Phonemize: text → IPA
        let lang = self.voices.iter()
            .find(|v| v.id == voice_id)
            .and_then(|v| v.language.clone())
            .unwrap_or_else(|| self.default_lang.clone());
        let phonemes = phonemize(text, &lang)?;

        // 2. Tokenize: IPA → token ids (via vocab.json)
        let tokens = tokenize(&phonemes, &self.model_dir)?;

        // 3. Run inference via ort
        let session_guard = self.session.lock().expect("kokoro session poisoned");
        let session = session_guard.as_ref().expect("session initialized");

        let input_ids = ort::Value::from_array(
            session.allocator(),
            &ndarray::Array2::from_shape_vec((1, tokens.len()), tokens)?
        ).map_err(|e| TtsError::Synth(format!("input tensor: {e}")))?;

        let ref_s = ort::Value::from_array(
            session.allocator(),
            &ndarray::Array2::from_shape_vec((1, 256), voice_vector)?
        ).map_err(|e| TtsError::Synth(format!("voice tensor: {e}")))?;

        let outputs = session.run(vec![input_ids, ref_s])
            .map_err(|e| TtsError::Synth(format!("inference: {e}")))?;

        // 4. Extract audio samples from output tensor
        let audio: Vec<f32> = outputs[0]
            .try_extract()
            .map_err(|e| TtsError::Synth(format!("extract audio: {e}")))?;

        Ok(SynthOutput {
            samples: audio,
            sample_rate: 24_000,
        })
    }

    fn voices(&self) -> &[VoiceMeta] {
        &self.voices
    }

    fn set_length_scale(&self, scale: f32) -> Result<(), TtsError> {
        // Kokoro uses a `speed` input tensor, not length_scale.
        // Store it for the next synth call. For v1, this is a no-op
        // (speed is hardcoded to 1.0 in the inference call above).
        // Plumb it through in a follow-up if needed.
        let _ = scale;
        Ok(()()
    }
}

#[cfg(feature = "kokoro")]
fn phonemize(text: &str, lang: &str) -> Result<String, TtsError> {
    // Fast path: espeak-ng (already a dep via piper-rs).
    // Quality path: misaki-rs (swap in before benchmark gate).
    let voice = match lang {
        "fr" => "fr-fr",
        "en" => "en-us",
        "es" => "es",
        "it" => "it",
        "pt" => "pt-br",
        "hi" => "hi",
        "ja" => "ja",
        "zh" => "zh",
        other => other,
    };
    espeak_rs::text_to_phonemes(text, voice, true)
        .map_err(|e| TtsError::Synth(format!("phonemize ({voice}): {e}")))
}

#[cfg(feature = "kokoro")]
fn tokenize(phonemes: &str, model_dir: &Path) -> Result<Vec<i64>, TtsError> {
    let vocab_path = model_dir.join("vocab.json");
    let vocab_json = std::fs::read_to_string(&vocab_path)
        .map_err(|e| TtsError::Synth(format!("vocab.json: {e}")))?;
    let vocab: HashMap<String, i64> = serde_json::from_str(&vocab_json)
        .map_err(|e| TtsError::Synth(format!("vocab parse: {e}")))?;

    phonemes
        .chars()
        .map(|c| {
            vocab.get(&c.to_string()).copied().ok_or_else(|| {
                TtsError::Synth(format!("unknown phoneme: {c:?}"))
            })
        })
        .collect()
}
```

**NOTE**: The `ort` API changes between versions. Check the exact
version's docs at https://ort.pyke.io/ for the correct API calls.
The code above is illustrative — adapt to the actual `ort` API.

### Acceptance

- [ ] `cargo build --all-targets --features nagent-tts/kokoro` passes
- [ ] `KokoroSynthesizer::discover` finds voices in a test fixture dir
- [ ] Unit test: voice id → language mapping (af_→en, ff_→fr, etc.)

---

## Step 4: Wire engine selection into `TtsEngine::load`

### Files

- `crates/nagent-tts/src/lib.rs` — modify `TtsEngine::load`
- `crates/nagent-tts/src/lib.rs` — add `engine` field to `TtsSettings`

### Changes to `TtsSettings`

```rust
pub struct TtsSettings {
    pub enabled: bool,
    /// Engine selection: "piper" (default) or "kokoro".
    pub engine: String,
    pub model_dir: PathBuf,
    // ... rest unchanged
}
```

### Changes to `TtsEngine::load`

```rust
pub async fn load(settings: &TtsSettings) -> Result<Option<Self>, TtsError> {
    if !settings.enabled {
        info!("TTS disabled; /v1/audio/* routes will not be registered");
        return Ok(None);
    }

    match settings.engine.as_str() {
        "piper" => {
            #[cfg(not(feature = "tts"))]
            {
                warn!("TTS engine=piper but built without `tts` feature");
                Ok(None)
            }
            #[cfg(feature = "tts")]
            {
                let piper = PiperSynthesizer::discover(&settings.model_dir)?;
                // ... existing piper construction code
                Ok(Some(Self { inner: Arc::new(piper), /* ... */ }))
            }
        }
        "kokoro" => {
            #[cfg(not(feature = "kokoro"))]
            {
                warn!("TTS engine=kokoro but built without `kokoro` feature");
                Ok(None)
            }
            #[cfg(feature = "kokoro")]
            {
                let kokoro = KokoroSynthesizer::discover(&settings.model_dir)?;
                let count = kokoro.voices().len();
                if count == 0 {
                    warn!("TTS engine=kokoro but no voices found in model_dir");
                } else {
                    info!(voices = count, "Kokoro TTS engine ready");
                }
                Ok(Some(Self {
                    inner: Arc::new(kokoro),
                    default_voice_en: settings.voice_en.clone(),
                    default_voice_fr: settings.voice_fr.clone(),
                    default_lang: settings.default_lang.clone(),
                    max_input_chars: settings.max_input_chars,
                    synth_lock: std::sync::Mutex::new(()),
                    synth_semaphore: Arc::new(tokio::sync::Semaphore::new(
                        settings.synth_concurrency.max(1),
                    )),
                    synth_queue: /* same as piper */,
                    synth_queue_timeout: /* same as piper */,
                }))
            }
        }
        other => Err(TtsError::Synth(format!(
            "unknown TTS engine: {other} (expected piper|kokoro)"
        ))),
    }
}
```

### Acceptance

- [ ] `cargo build --all-targets` passes (both with and without `kokoro` feature)
- [ ] `TtsEngine::load` with `engine="piper"` works as before
- [ ] `TtsEngine::load` with `engine="kokoro"` and no feature → warning + None
- [ ] `TtsEngine::load` with `engine="kokoro"` and feature → KokoroSynthesizer

---

## Step 5: Config plumbing

### Files

- `crates/nagent-voice-service/src/config.rs` — add `engine` to `TtsSection`
- `crates/nagent-server/src/config_file.rs` — add `engine` to TOML config
- `crates/nagent-server/src/config/mod.rs` — resolve env var

### Voice service `TtsSection`

```rust
pub struct TtsSection {
    #[serde(default)]
    pub enabled: bool,
    /// Engine: "piper" (default) or "kokoro".
    #[serde(default = "default_engine")]
    pub engine: String,
    #[serde(default = "default_tts_model_dir")]
    pub model_dir: String,
    // ... rest unchanged
}

fn default_engine() -> String {
    "piper".to_string()
}
```

Env var: `VOICE_TTS_ENGINE`.

Update `From<&TtsSection> for nagent_tts::TtsSettings`:

```rust
impl From<&TtsSection> for nagent_tts::TtsSettings {
    fn from(t: &TtsSection) -> Self {
        Self {
            enabled: t.enabled,
            engine: t.engine.clone(),
            model_dir: PathBuf::from(&t.model_dir),
            // ... rest unchanged
        }
    }
}
```

Update `apply_env_overrides`:

```rust
if let Some(v) = env_opt("VOICE_TTS_ENGINE") {
    cfg.tts.engine = v;
}
```

### Acceptance

- [ ] `cargo build --all-targets` passes
- [ ] `VOICE_TTS_ENGINE=kokoro` is picked up
- [ ] TOML `engine = "kokoro"` is picked up
- [ ] Default is `"piper"` (no behavior change for existing deployments)

---

## Step 6: Download script

### Files

- `scripts/download-kokoro-voices.sh` (new)

### Script

```bash
#!/usr/bin/env bash
# Download Kokoro-82M ONNX model + voice vectors from HuggingFace.
#
# Supply-chain rule: pin exact revision + verify SHA-256.
# Prefer the onnx-community/ mirror (upstream hexgrad account was
# compromised Nov 2026).
#
# Usage:
#   scripts/download-kokoro-voices.sh [voice_id ...]
#   scripts/download-kokoro-voices.sh af_heart af_bella ff_siwis
#
# With no arguments, downloads the defaults: af_heart (EN), ff_siwis (FR).

set -euo pipefail

DEFAULT_VOICES=(af_heart ff_siwis)

# Pin exact revision — do NOT use "main".
# Check https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/commits/main
HF_REPO="onnx-community/Kokoro-82M-v1.0-ONNX"
HF_REVISION="<PINNED_COMMIT_SHA>"  # TODO: fill in at implementation time

# SHA-256 checksums — generate at pin time, verify on every download.
# TODO: fill in at implementation time after first verified download.
declare -A CHECKSUMS=(
    ["kokoro-q8.onnx"]="<SHA256>"
    ["vocab.json"]="<SHA256>"
    ["voices/af_heart.bin"]="<SHA256>"
    ["voices/ff_siwis.bin"]="<SHA256>"
)

DEST_DIR="${TTS_MODEL_DIR:-./models/kokoro}"
BASE_URL="https://huggingface.co/${HF_REPO}/resolve/${HF_REVISION}"

if [ "$#" -gt 0 ]; then
    VOICES=("$@")
else
    VOICES=("${DEFAULT_VOICES[@]}")
fi

mkdir -p "${DEST_DIR}/voices"

download_and_verify() {
    local path="$1"
    local url="${BASE_URL}/${path}"
    local dest="${DEST_DIR}/${path}"
    local expected="${CHECKSUMS[$path]:-}"

    if [ -f "${dest}" ]; then
        echo "  - ${path}: already present, skipping" >&2
        return
    fi

    echo "  - downloading ${path}…" >&2
    curl -fL --retry 3 -o "${dest}" "${url}"

    if [ -n "${expected}" ]; then
        local actual
        actual=$(sha256sum "${dest}" | cut -d' ' -f1)
        if [ "${actual}" != "${expected}" ]; then
            echo "error: SHA-256 mismatch for ${path}" >&2
            echo "  expected: ${expected}" >&2
            echo "  actual:   ${actual}" >&2
            rm -f "${dest}"
            exit 1
        fi
        echo "  - ${path}: sha256 verified" >&2
    else
        echo "  - WARNING: ${path}: no checksum pinned, skipping verification" >&2
    fi
}

echo "Downloading Kokoro-82M (revision ${HF_REVISION})…" >&2

# Core model files
download_and_verify "kokoro-q8.onnx"
download_and_verify "vocab.json"

# Voice vectors
for voice in "${VOICES[@]}"; do
    download_and_verify "voices/${voice}.bin"
done

echo "Done. Files in ${DEST_DIR}:" >&2
find "${DEST_DIR}" -type f | sed 's/^/  - /' >&2
```

**At implementation time**:
1. Browse to `https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX`
2. Pick a stable revision (commit SHA, not branch name)
3. Download files manually, compute SHA-256, fill in the `CHECKSUMS` array
4. Set `HF_REVISION` to the pinned commit SHA

### Acceptance

- [ ] Script runs without error
- [ ] Downloaded files pass SHA-256 verification
- [ ] `KokoroSynthesizer::discover` finds the downloaded voices
- [ ] Idempotent: second run skips existing files

---

## Step 7: Voice defaults

Update default voice IDs for Kokoro. The current defaults are Piper
voice IDs (`en_US-lessac-medium`, `fr_FR-upmc-medium`). Kokoro uses
different IDs.

### Files

- `crates/nagent-voice-service/src/config.rs` — update defaults

### Changes

```rust
fn default_voice_en() -> String {
    // Piper: "en_US-lessac-medium"
    // Kokoro: "af_heart" (highest-graded English voice, grade A)
    "af_heart".to_string()  // when engine=kokoro
}

fn default_voice_fr() -> String {
    // Piper: "fr_FR-upmc-medium"
    // Kokoro: "ff_siwis" (only French voice, grade B/B−)
    "ff_siwis".to_string()  // when engine=kokoro
}
```

**Better approach**: make defaults engine-aware. When `engine=kokoro`,
use Kokoro voice IDs. When `engine=piper`, use Piper voice IDs. This
avoids breaking existing Piper deployments.

```rust
impl TtsSection {
    fn effective_voice_en(&self) -> String {
        if self.engine == "kokoro" && self.voice_en == default_voice_en_piper() {
            "af_heart".to_string()
        } else {
            self.voice_en.clone()
        }
    }
}
```

Or simpler: document that operators switching to Kokoro must also
update `voice_en`/`voice_fr` in their config. The `GET /v1/audio/voices`
endpoint returns the available voices so the UI can populate selectors
dynamically.

### Acceptance

- [ ] `GET /v1/audio/voices` returns Kokoro voice IDs when engine=kokoro
- [ ] Default voice resolution works for both engines

---

## Step 8: Tests

### Unit tests (`crates/nagent-tts/src/kokoro.rs`)

- Voice discovery: empty dir, missing dir, valid fixture
- Voice ID → language mapping (af_→en, bf_→en, ff_→fr, etc.)
- Voice vector loading: correct size (1024 bytes), wrong size error
- Tokenize: known phonemes → correct token IDs, unknown phoneme → error
- Phonemize: English and French input → non-empty IPA output

### Integration tests

- `TtsEngine::load` with `engine="kokoro"` → returns Some (with feature)
- `TtsEngine::load` with `engine="kokoro"` → returns None + warning (without feature)
- `TtsEngine::load` with `engine="invalid"` → error
- `synth_wav` with Kokoro engine → valid WAV header (mock or real model)
- `GET /v1/audio/voices` → returns Kokoro voices

### Benchmark gate (before flipping default)

Create `scripts/benchmark-tts.sh`:

```bash
#!/usr/bin/env bash
# Benchmark gate: Kokoro FR MOS >= Piper FR + 0.5 AND CPU RTF >= 5x.
# Run on the reference machine before flipping engine default.
#
# Usage: scripts/benchmark-tts.sh

set -euo pipefail

# Fixed EN+FR test set (~20 sentences each)
# Measure: synthesis time, audio duration → RTF
# MOS scoring requires human listeners — this script measures RTF only.
# MOS comparison is a manual listening test.

echo "=== Kokoro vs Piper RTF benchmark ==="
echo "TODO: implement RTF measurement"
echo "TODO: document MOS listening test procedure"
```

The MOS (Mean Opinion Score) comparison is inherently manual — document
the procedure: 20 FR sentences, blind A/B listening, score 1-5, compute
mean. Gate: Kokoro FR MOS ≥ Piper FR MOS + 0.5.

### Acceptance

- [ ] `cargo test -p nagent-tts` passes (with and without `kokoro` feature)
- [ ] `cargo test -p nagent-voice-service` passes
- [ ] e2e: `POST /v1/audio/speech` with Kokoro engine returns valid WAV

---

## Step 9: Documentation

### Files

- `docs/architecture.md` — update `nagent-tts` crate description
- `README.md` — add `VOICE_TTS_ENGINE` env var
- `docs/examples/voice-service.toml.example` — add `engine` field
- `docs/integrations/tts.md` (new or update existing) — Kokoro setup guide

### Content for docs

- How to download Kokoro models (`scripts/download-kokoro-voices.sh`)
- Engine selection (`engine = "piper" | "kokoro"`)
- Voice ID differences between engines
- Known limitation: French has only 1 Kokoro voice (`ff_siwis`, B/B−)
- Benchmark gate procedure
- Supply-chain pinning (HF revision + SHA-256)

### Acceptance

- [ ] All docs updated in the same commit (AGENTS.md §5)
- [ ] `cargo fmt` clean
- [ ] `cargo clippy` clean
- [ ] `cargo audit` clean
- [ ] Zero warnings on `cargo build --all-targets`

---

## Implementation order

1. **Step 1** (dependencies) — add `ort`, `ndarray`; decide on G2P approach
2. **Step 2** (G2P/phonemizer) — espeak fast path first
3. **Step 3** (KokoroSynthesizer) — core engine implementation
4. **Step 4** (TtsEngine::load) — wire engine selection
5. **Step 5** (config) — `engine` field, env var, TOML
6. **Step 6** (download script) — pinned revision + SHA-256
7. **Step 7** (voice defaults) — engine-aware defaults
8. **Step 8** (tests) — unit + integration + benchmark gate
9. **Step 9** (docs) — same commit

Each step should be a separate commit. Do not commit until the user
explicitly asks (AGENTS.md §7).

---

## Known risks

| Risk | Mitigation |
|---|---|
| `misaki-rs` doesn't exist on crates.io | Start with espeak-ng (Option B), create misaki-rs as workspace crate later |
| `ort` API instability (pre-1.0) | Pin exact version, check docs at ort.pyke.io |
| French quality below Piper | Benchmark gate prevents default flip; Piper stays selectable |
| Model file too large (~327 MB fp32) | Use q8 quantized (~86 MB); document disk requirement |
| HF account compromise | Pin revision + SHA-256; use onnx-community mirror |
| `ort` build complexity | `ort` supports `download` strategy (prebuilt binaries); document build deps |