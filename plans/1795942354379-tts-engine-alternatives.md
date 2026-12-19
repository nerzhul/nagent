# Plan — Local TTS engine alternatives to Piper (more natural, Linux, open source)

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §3.5 (2026-12-14) — recommendation, integration steps, benchmark gate
> and Piper fallback live there. This annex retains the research record
> not carried into the consolidated plan: requirements, the full
> candidate comparison table, and the risk analysis. The full original
> is in the git history.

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