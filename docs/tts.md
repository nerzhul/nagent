# Text-to-Speech subsystem

Plan 1791998742957 (voice split) moved TTS out of `nagent-server` into
the standalone `nagent-voice-service` process. Plan 1797500000003
added the Kokoro-82M engine as an opt-in alternative to Piper. This
document covers the engine selection, the Kokoro supply chain and the
benchmark gate that guards any future default flip.

The HTTP surface (`POST /v1/audio/speech`, `GET /v1/audio/voices`),
the JWT auth flow and the Piper configuration table live in the README
("Text-to-Speech"); this file documents the engine layer.

## Engines

| Engine | Cargo feature | Model layout | Voices | Output rate |
|---|---|---|---|---|
| `piper` (default) | always compiled | `<id>.onnx` + `<id>.onnx.json` per voice in `model_dir` | one model per voice | per voice (typically 22 050 Hz) |
| `kokoro` | `nagent-tts/kokoro` | `onnx/model_q8f16.onnx` + `tokenizer.json` + `voices/<id>.bin` in `model_dir` | one shared model + 256-float style matrices | 24 000 Hz (fixed) |

Selection is runtime config: `[tts].engine = "piper" | "kokoro"` (env
`VOICE_TTS_ENGINE`). An unknown value fails boot with a loud error.
When the selected engine's cargo feature is off, boot warns and the
`/v1/audio/*` routes stay unregistered (the binary still serves STT).

### Kokoro specifics

- **Inference contract** (per the model card): text → IPA phonemes →
  char-level token ids (`tokenizer.json`'s `model.vocab`) → pad-wrapped
  with the `$` token (id 0) at both ends → ONNX inputs `input_ids`
  `[1, N≤512]` (i64), `style` `[1, 256]` (f32, the voice matrix row
  indexed by the UNPADDED token count), `speed` `[1]` (f32, hardcoded
  1.0 in v1). Output `[0]` is the 24 kHz waveform.
- **G2P**: espeak-ng via `espeak-rs` — the same backend Piper uses,
  and the fallback path of the misaki G2P upstream, not its primary.
  Phoneme inventories differ slightly: characters outside the Kokoro
  vocab are dropped; an output that maps to nothing is an error. The
  misaki-rs swap is planned before the benchmark gate.
- **Voice ids**: `[lang][gender]_[name]` — `a`/`b` = English
  (American/British), `e` = Spanish, `f` = French, `h` = Hindi,
  `i` = Italian, `j` = Japanese, `p` = Portuguese, `z` = Mandarin.
  French has exactly one voice (`ff_siwis`, grade B/B−) — this is
  why the FR listen below can actually block a default flip.
- **Default projection**: when `engine = "kokoro"` and `voice_en` /
  `voice_fr` are left at their Piper defaults, the config projects
  them onto `af_heart` / `ff_siwis`. Explicitly configured voices are
  always kept as-is.
- **Input budget**: the model context is 512 tokens; the pad wrap
  consumes 2, so at most 510 phoneme tokens per call. Longer inputs
  are rejected with an actionable error (text chunking is a
  follow-up).
- **ORT session**: `GraphOptimizationLevel::Level1` — the extended
  level's NCHWc convolution transformer segfaults on this model's
  graph with the statically linked runtime (observed 2026-12-19,
  ort-sys 2.0.0-rc.12 download-binaries build). Level1 keeps
  semantics-preserving rewrites (constant folding, node elimination)
  and skips the layout transformer. Revisit when ort/onnxruntime ship
  a fix — the extended level is pure performance for this model.

## Supply chain

The upstream `hexgrad` HuggingFace account was compromised in Nov
2026. `scripts/download-kokoro-voices.sh` therefore:

- prefers the `onnx-community/Kokoro-82M-v1.0-ONNX` mirror;
- pins an exact revision (commit SHA `1939ad2a…`, never the `main`
  branch name);
- pins a SHA-256 per file (`onnx/model_q8f16.onnx`,
  `tokenizer.json`, `voices/af_heart.bin`, `voices/ff_siwis.bin`) and
  verifies every download AND every already-present file (a mismatch
  re-downloads);
- refuses to install any file without a pinned checksum.

Bump the revision together with the checksums (re-download, re-hash)
when upstream ships a new model revision.

Model license: Apache-2.0 (Kokoro-82M). Piper voices remain
CC-BY-NC-SA (some MIT) — see the README attribution section.

## Benchmark gate (before any default flip)

Kokoro is not the default engine. Flipping `[tts] engine` away from
`piper` requires passing this gate:

1. **Corpus + latency + WER** — run `scripts/benchmark-tts.sh`
   against a voice-service instance per engine (or reconfigure
   between runs):

   ```
   # Piper instance
   VOICE_TTS_ENABLED=true VOICE_TTS_ENGINE=piper \
   VOICE_TTS_MODEL_DIR=./models/piper \
   ./target/debug/nagent-voice-service &

   # Kokoro instance (built with --features nagent-tts/kokoro)
   VOICE_TTS_ENABLED=true VOICE_TTS_ENGINE=kokoro \
   VOICE_TTS_MODEL_DIR=./models/kokoro \
   ./target/debug/nagent-voice-service &
   ```

   The script synthesizes a fixed EN + FR text per voice, records
   per-sample latency, and — when a whisper CLI is on PATH —
   transcribes each sample and computes word error rate against the
   reference text. Output: `tts-benchmark-<ts>/results.tsv` + the WAV
   corpus.

2. **MOS listening test (manual, the actual gate)** — a human listens
   to the EN + FR samples from BOTH engines and scores naturalness
   1–5 (MOS). Sign-off criteria:
   - EN: Kokoro ≥ Piper on average across listeners;
   - FR: Kokoro `ff_siwis` must not be noticeably worse than Piper
     `fr_FR-upmc-medium` (single-voice language — this is the part
     that can block the flip);
   - no engine may regress intelligibility (WER within noise of the
     other).

3. **Record the decision** — append the date, the MOS averages and
   the sign-off to this file (or the plan it came from). Only then
   may `TtsSection::default_engine()` flip (and the README/config
   defaults with it).

Until the gate passes, `piper` stays the default and Kokoro remains
an explicit operator opt-in.