# Plan — Local TTS engine alternatives to Piper (more natural, Linux, open source)

Status: proposal, not implemented — re-audited 2026-12-14 against HEAD
`7d9d2eb`: `crates/nagent-tts` still ships Piper only (no `kokoro`
module, no engine config). Research + integration plan for replacing
or supplementing the Piper ONNX engine in `crates/nagent-tts`
(`Synthesizer` trait, `PiperSynthesizer` behind the `tts` cargo
feature) with a more natural-sounding local engine. Note: the external
voice-service split this plan leaned on has since **landed**
(`f94f805`): TTS config/routes/tests now live in
`crates/nagent-voice-service` — the integration anchors below are
updated accordingly.

## Goal

Piper (`en_US-lessac-medium` / `fr_FR-upmc-medium`) sounds robotic, especially
in French. We want one or more **local-only, Linux-native, open-source** TTS
engines that (a) sound clearly more natural, (b) keep French + English at
parity with today's two default voices, (c) fit the existing
`nagent-tts` abstraction so `/v1/audio/speech` and `/v1/audio/voices` keep
working unchanged, and (d) stay within the license policy enforced by
`deny.toml` (permissive family only: MIT / Apache-2.0 / BSD / MPL-2.0 —
model-weight licenses are not cargo deps but we apply the same policy: no
NC / research-only weights).

## Requirements

- Inference 100% local (no cloud API), Linux x86_64 (and ideally ARM).
- Open source with a permissive license (Apache-2.0 / MIT) for code AND
  weights — the project is source-available, so CC-BY-NC / CPML / OpenRAIL
  style restrictions on generated audio are a problem.
- French and English voices with quality strictly better than Piper.
- CPU-feasible for the default deployment (the current default is CPU-only
  Piper, concurrency 1); a GPU path is acceptable as an opt-in.
- Integrates behind the existing `Synthesizer` trait
  (`crates/nagent-tts/src/lib.rs`): `synth(text, voice_id) -> SynthOutput`,
  `voices() -> &[VoiceMeta]`, optional `set_length_scale`.

## Candidate comparison (state as of December 2026)

| Model | License (code / weights) | Params | FR? | Hardware | Speed (rel.) | Cloning | Rust/ONNX path | Maintenance | Verdict |
|---|---|---|---|---|---|---|---|---|---|
| **Kokoro-82M** (hexgrad) | Apache-2.0 / Apache-2.0 | 82M | yes (`ff_siwis` etc., 8-9 langs) | CPU ok (~330MB ONNX), GPU faster | ~13x realtime GPU, fast CPU | no | ONNX + `ort` (already in tree via piper-rs); `misaki-rs` for G2P; `kokoro-rs` (ghchinoy), `kokoros` (lucasjinreal), `kokoro-en` crates prove the path | stale since Apr 2025, **HF account compromised Nov 2026 → pin revision + checksums** | #1 TTS Arena Jan 2026, weights <1GB | **Recommended default** |
| **Supertonic 3** (Supertone) | MIT / **OpenRAIL-M** | 99M | yes (31 langs) | CPU, ~0.5GB, ~400MB assets | ~4x realtime CPU, 0.33 s per 1 s speech on 1 thread | custom styles (paid builder) | pure ONNX, trivial to serve | **archived Sept 2026, no updates**; OpenRAIL-M restricts some uses | Best CPU speed + expression tags (`<laugh>`), but license/maintenance risk — acceptable for personal use, flag in docs |
| **MOSS-TTS-Nano** (OpenMOSS) | Apache-2.0 / Apache-2.0 | 100M | 20 langs (check FR) | CPU realtime on 4 cores, 48 kHz stereo | realtime CPU | yes, short clip | ONNX CPU build since Apr 2026 | active (MOSS-TTS-Local 4B in sglang June 2026) | Emerging, Apache-clean alternative to Supertonic for CPU |
| **Qwen3-TTS 0.6B/1.7B** (Alibaba) | Apache-2.0 / Apache-2.0 | 0.6B / 1.7B | yes (10 langs incl. FR) | NVIDIA GPU 6-8 GB VRAM (97 ms first packet, streaming); CPU = ~0.2x realtime, not viable | slow on CPU, fast on GPU | yes, 3 s clip; voice design from text | Python `qwen-tts` / vLLM-Omni; ONNX export not official → sidecar service | active, day-0 vLLM-Omni support | **Recommended GPU path**, best cloning/voice-design, via sidecar |
| **Chatterbox Multilingual V3** (Resemble AI) | MIT / MIT | 0.5B | yes (23 langs) | CPU slower than realtime in ONNX | ~1.1x GPU (Turbo) | yes, 3-5 s + emotion exaggeration | ONNX conversions exist (onnx-community) | **retired Aug 2026** | Good cloning quality, but frozen; keep as fallback only |
| **Pocket TTS** (Kyutai) | MIT | 100M | models are English-focused | CPU, 2 cores | realtime CPU | yes, 5 s clip | Python | active | CPU cloning, English |
| **Dia2** (Nari Labs) | Apache-2.0 | 1B / 2B | English-centric | GPU only | heavy | no | PyTorch | active | Dialogue/non-verbals, wrong fit for fr chat replies |
| **OmniVoice** (k2-fsa) | Apache-2.0 / **CC BY-NC weights** (tokenizer: Higgs Audio Community License) | ~0.3-1B | 600+ langs incl. FR | GPU, RTF 0.022 batch | very fast | yes + voice design | Python | active | **Excluded: NC weights** |
| XTTS v2 (Coqui) | MPL-2.0 code / **CPML weights (NC, outputs inherit)** | 467M | yes | GPU | slow | yes | — | fork maintained | **Excluded: NC** |
| F5-TTS | MIT code / **CC-BY-NC weights** | — | yes | GPU | slow | no | — | — | **Excluded: NC** |
| Fish Speech S2 (Pro) | community / research license (**NC**) | — | yes | 12-24 GB | slow | yes | — | — | **Excluded: NC** |
| IndexTTS-2.5 | commercial-restricted license, 5 langs, **no FR** | — | no | GPU | slow | yes | — | — | **Excluded: license + no FR** |
| Higgs Audio v2/v3 (Boson) | research / NC + Creator Grant | 3B | yes | GPU | — | yes | — | — | **Excluded: NC** |

## Recommendation

1. **Default engine (CPU, drop-in): Kokoro-82M via ONNX in Rust.**
   Apache-2.0 end-to-end, ONNX export already published
   (`onnx-community/Kokoro-82M-v1.0-ONNX`), French voice available
   (`ff_siwis` and others), ~82M params run comfortably on CPU, and it topped
   the TTS Arena in Jan 2026 — a large naturalness jump over Piper's
   VITS-based voices. Rust integration is proven: `ort` (already in our dep
   tree via `piper-rs` → `ort-sys`, so `deny.toml` needs no change) + a
   `.onnx` session + voice `.bin` embeddings + G2P via `misaki-rs`
   (pure Rust, supports French; the `ghchinoy/kokoro-rs` CLI does exactly
   this). Same model-dir convention as Piper (`model_dir` holding the ONNX
   + voices), so `VoiceMeta` discovery, `/v1/audio/voices`, and the UI voice
   selector work unchanged. **Pin the HF revision and verify SHA-256 of the
   weights** (Nov 2026 HF account takeover of hexgrad/Kokoro-82M).
2. **Fast-CPU alternative: Supertonic 3** (31 langs incl. FR, expression
   tags, ~0.5 s per second of audio on one core, 400 MB). Ship it as an
   opt-in engine; document the OpenRAIL-M weight license and the Sept 2026
   archival. MOSS-TTS-Nano (Apache-2.0, CPU realtime) is the license-clean
   alternative if Supertonic's terms are unacceptable.
3. **GPU path (quality + cloning): Qwen3-TTS 0.6B/1.7B behind a sidecar.**
   Apache-2.0, French included, 3-second voice cloning and text-based voice
   design, streaming. Not a Rust/ONNX fit (official runtime is Python /
   vLLM-Omni), so expose it through the external voice-service split —
   **landed** (`f94f805`): `nagent-voice-service` **is** the sidecar host;
   `[tts] engine = "sidecar"`, `sidecar_url = "http://127.0.0.1:8082"`,
   and `nagent-voice-service` proxies to a local Qwen3-TTS HTTP server
   (or Qwen3 runs as the voice service's TTS backend behind the same
   `Synthesizer`-shaped seam).
4. **Keep Piper as the legacy/fallback backend** (`engine = "piper"`) for
   deployments that already have voices on disk; note upstream Piper moved
   to the GPL-3.0 `piper1-gpl` fork (old MIT weights still usable).

## Integration steps (nagent)

1. `crates/nagent-tts/src/kokoro.rs` (new, behind a `kokoro` cargo feature
   alongside `tts`): `KokoroSynthesizer` implementing `Synthesizer` —
   discover voices from `*.bin` files in `model_dir/voices`, load
   `model.onnx` (+ `model_quantized.onnx` option) once via `ort`, phonemize
   with `misaki-rs`, run inference per request, return `SynthOutput`
   (24 kHz mono f32). Reuse the existing `synth_lock` + bounded-pool pattern
   from `TtsEngine` unchanged.
2. `crates/nagent-tts/Cargo.toml`: add optional `ort` + `misaki-rs` deps
   under `kokoro` feature; keep `piper-rs` under `tts`. Run `cargo deny
   check` — `ort-sys` is already allowed; confirm `misaki-rs` is
   MIT/Apache-2.0.
3. `crates/nagent-voice-service/src/config.rs` (`TtsSection`): add
   `engine` enum (`piper` | `kokoro` | `sidecar`), `sidecar_url`, keep
   `voice_en` / `voice_fr` / `default_lang` (map to Kokoro voice ids, e.g.
   `voice_fr = "ff_siwis"`). Env vars `VOICE_TTS_ENGINE`,
   `VOICE_TTS_SIDECAR_URL` (the voice service's `VOICE_*` prefix).
   Update `docs/examples/*.toml` (voice.toml) and the README/voice docs
   TTS section (AGENTS.md §5).
4. `crates/nagent-voice-service/src/tts_routes.rs`: dispatch on engine;
   for `sidecar`, forward `POST /v1/audio/speech` to the sidecar and
   stream the WAV back (keeps the browser contract identical —
   `nagent-server`'s `[voice.external]` proxy is untouched).
5. `scripts/download-kokoro-voices.sh` (new, mirrors
   `scripts/download-piper-voices.sh`): pinned HF revision + sha256 check.
6. Tests: unit tests with `MockSynthesizer` unchanged; integration test
   in `crates/nagent-voice-service/tests/integration.rs` for the engine
   dispatch + sidecar mock; a `#[cfg(feature = "kokoro")]` discovery test
   with a fake voices dir (same pattern as the Piper discovery tests in
   `crates/nagent-tts/src/lib.rs`, e.g.
   `piper_discover_finds_voice_with_double_extension`).
7. Benchmark gate before switching the default: fixed EN+FR text set
   (~20 sentences each), side-by-side listening panel, assert Kokoro FR
   MOS ≥ Piper FR + 0.5 and CPU RTF ≥ 5x on the reference machine; record
   numbers in the PR description.

## Risks and mitigations

- **Supply chain**: hexgrad HF account was compromised (Nov 2026) and weights
  altered. Mitigation: pin exact HF revision, verify SHA-256 in the download
  script, prefer the `onnx-community/` mirror, mirror weights into our own
  storage for production.
- **French quality of Kokoro**: only "battle-tested" in English upstream;
  `ff_siwis` is decent but evaluate against `fr_FR-upmc-medium` before
  flipping the default (step 7 gate). Fallback: keep `engine = "piper"`
  selectable per deployment.
- **License drift**: Supertonic archived + OpenRAIL-M, Chatterbox retired —
  treat both as non-default, document the terms in README. Kokoro/Qwen3/MOSS
  are Apache-2.0, stable.
- **Memory**: Kokoro ONNX ~330 MB (quantized less) vs Piper ~50 MB per
  voice; the lazy per-voice model cache pattern from `PiperSynthesizer`
  applies (Kokoro has a single shared model + per-voice `.bin`, so it is
  actually cheaper than multi-voice Piper).
- **G2P**: misaki-rs gives Python-pipeline parity for French; if a gap
  appears, fall back to espeak-ng phonemes (already a build dep via
  piper-rs) — decide during implementation, keep one code path.
- **Sidecar auth**: reuse the HMAC JWT minted by `GET /api/voice/token`
  from the voice-service plan for the Qwen3 sidecar; never expose it raw.

## Out of scope

- Voice-cloning UI (user uploads a reference clip) — separate plan.
- Training/fine-tuning our own voice.
- Docker image for the Qwen3-TTS sidecar.
- STT side (whisper) — untouched.
- Removing Piper in the same commit (keep as fallback engine).

## Next steps

1. Spike (1-2 days): build `ghchinoy/kokoro-rs` (or a minimal `ort` +
   `misaki-rs` example) on this machine, synthesize the benchmark FR/EN set,
   listen, compare vs current `fr_FR-upmc-medium` / `en_US-lessac-medium`.
2. If the spike passes the MOS gate: implement steps 1-6 above behind the
   `kokoro` cargo feature, default-off.
3. Flip `engine` default to `kokoro` in a follow-up commit once the download
   script + checksums are in place.
