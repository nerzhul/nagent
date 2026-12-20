# Plan — Local TTS engine alternatives to Piper (more natural, Linux, open source)

> **Superseded** by `plans/1797281405596-consolidated-global-plan.md`
> §3.3 — recommendation, integration steps, benchmark gate
> and Piper fallback live there. This annex retains the research record
> not carried into the consolidated plan: requirements, the full
> candidate comparison table, and the risk analysis. The full original
> is in the git history.
>
> **Update (2026-12-20)**: Kokoro-82M v1 server-side engine shipped in
> commit `17d48f6` (opt-in `kokoro` cargo feature, espeak-ng G2P fast
> path). Remaining work tracked in consolidated plan §3.3: misaki-rs
> G2P swap, benchmark gate, v2 browser TTS, Android. The research
> below (language support, footprint, browser/Android deployment
> options) remains the reference for those follow-ups.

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

## Kokoro language support (verified December 2026)

8 languages, 54 voices total. Voice naming: `[lang][gender]_[name]`
(e.g. `af_heart` = American Female "Heart", `ff_siwis` = French Female
"Siwis").

| Language | Prefix | Voices | Quality grade |
|---|---|---|---|
| English US | `af_` / `am_` | 20 (11F + 9M) | A (af_heart) to B+ |
| English UK | `bf_` / `bm_` | 8 (4F + 4M) | B+ to B− |
| Japanese | `jf_` / `jm_` | 5 (4F + 1M) | not graded |
| Mandarin Chinese | `zf_` / `zm_` | 8 (4F + 4M) | not graded |
| Spanish | `ef_` / `em_` | 3 (1F + 2M) | not graded |
| **French** | `ff_` | **1 (ff_siwis only)** | **B/B−** (<11h training data) |
| Hindi | `hf_` / `hm_` | 4 (2F + 2M) | not graded |
| Italian | `if_` / `im_` | ~2 | not graded |
| Brazilian Portuguese | `pf_` / `pm_` | ~3 | not graded |

French is the weak spot: single voice, graded B/B−, significantly below
the top English voices (af_heart graded A). The benchmark gate in the
consolidated plan §3.3 must validate FR quality before flipping the
default.

## Footprint (verified December 2026)

| Variant | Size | Notes |
|---|---|---|
| ONNX fp32 | ~327 MB | full precision, 310 MB `.onnx.data` |
| ONNX q8 (int8) | ~86 MB | "no noticeable difference" (Xenova) |
| ONNX q4 | ~40 MB | slight degradation |
| CoreML INT8 (iOS) | ~80 MB | 1 bucket quantization |
| Per-voice embedding | ~1 KB | 256-float `.bin` per voice |
| Audio output | 24 kHz | — |

Single shared model + per-voice `.bin` files. Cheaper than multi-voice
Piper (~50 MB per voice) beyond ~7 voices.

## Browser deployment (researched December 2026)

Kokoro runs 100% client-side in the browser via ONNX Runtime Web.
Existing projects: `kokoro-js` (Xenova/HF, npm), `kokoro-webgpu`
(webml-community), HeadTTS, offlinetts.com, kokoroweb.app.

| Runtime | Performance | Requirements |
|---|---|---|
| WebGPU | real-time (10s audio in ~1s) | WebGPU-capable browser |
| WASM multi-thread | good | COOP/COEP headers (SharedArrayBuffer) |
| WASM single-thread | slow fallback | none (default) |

Model cached in IndexedDB/Cache API after first download. Reload: ~300–600 ms.

**Blocker for French**: the G2P (grapheme-to-phoneme) must also run in
the browser. English G2P is already ported in `kokoro-js`. French G2P
options evaluated:

| Option | License | French | Verdict |
|---|---|---|---|
| `misaki-rs` → WASM | Apache-2.0 | yes (port needed) | **Recommended** — single Rust codebase for server+browser+Android |
| MisakiSharpJS (C#→WASM) | Apache-2.0 | unverified | Heavy toolchain; `github.com/thuongvovan/MisakiSharpJS` |
| ephone (eSpeak-NG WASM) | **GPLv3** | yes | License-incompatible with source-available |
| Google LiteRT-LM FrenchG2p | Apache-2.0 | yes (C++ rule-based) | Possible v2 fallback; quality unverified |

## Android deployment (researched December 2026)

Kokoro runs on Android via ONNX Runtime. Existing projects:
`ffmpegkit-maintained/kokoro-android` (prebuilt AAR, espeak-ng G2P),
`NekoSpeak` (Kotlin misaki port), Soniqo (8-language phonemizers).

**Recommended path**: `misaki-rs` compiled as NDK `.so` + Kokoro ONNX
via `onnxruntime-android`. Same G2P codebase as server and browser —
no fragmentation across platforms.