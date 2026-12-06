# Plan — Extract STT and TTS into an External Voice Service

Status: **implemented** (2026-11-27). This file used to hold the full
step-by-step plan; everything below was done and the detailed sections
were removed. The living documentation is:

- `docs/architecture.md` §1.4 — the voice service and the JWT auth flow.
- `README.md` — quick start (two processes + shared secret), cargo
  features, Docker build args, k8s overlays, env/TOML tables.
- `docs/examples/config.toml.example` — server side (`[voice.external]`,
  REQUIRED, fail-closed at boot).
- `docs/examples/voice-service.toml.example` — voice service side.
- `deploy/docker-compose.yml`, `Dockerfile` / `Dockerfile.voice`,
  `deploy/k8s/` (base + overlays; prod exposes both services through a
  Traefik `Gateway` + `HTTPRoute`s).

## Final shape (as implemented)

- `nagent-server` never compiles STT/TTS code — no embedded mode, no
  `voice-embedded` cargo feature, no `#[cfg]` gating. `src/stt/` and
  `src/tts/` are deleted; the server mints the browser JWT at
  `GET /api/voice/token` and refuses to boot without `[voice.external]`.
- New binary crate `crates/nagent-voice-service` serves `/ws?token=` and
  `/v1/audio/*` (bearer JWT), stateless, on `:8081`. The whisper-rs and
  Piper backends are **always compiled** (no on/off cargo features; only
  the `whisper-rs-*` GPU variants are build-time). On/off and mock-vs-real
  are runtime config: `[stt].enabled`, `stt.backend = "whisper"|"mock"`,
  `[tts].enabled` in `voice.toml` (`VOICE_*` env overrides).
- JWT = HS256 via the `jsonwebtoken` crate, behind the typed facade
  `nagent-support::jwt` (`encode_hs256` / `decode_hs256`, wall clock).
- The web UI does not probe the voice service: `/api/features` is
  authoritative (`stt`/`tts` mirror `[voice.external]`); a down voice
  service surfaces as clean request errors at use time.
- Dead server config was removed (not "parsed but ignored"):
  `[stt]`, `[tts]`, the audio/WS knobs under `[server.limits]`,
  `stt_per_min`, and the inference-queue knobs under `[server]` are
  rejected as unknown keys at boot (`deny_unknown_fields`).
- Packaging: `Dockerfile` (voice-less server) + `Dockerfile.voice`
  (`BACKEND=cpu|vulkan|cuda|hipblas`), docker-compose profiles,
  kustomize base + dev/prod/prod-gpu-nvidia overlays with Traefik
  Gateway API (`Gateway/nagent-gateway` + two `HTTPRoute`s +
  cert-manager Certificates), CI builds both images and installs the
  voice system build deps, release pushes `nagent/nagent-server` and
  `nagent/nagent-voice-service` multi-arch.

## Amendments decided during implementation

1. Docker / Kustomize packaging is IN scope.
2. No embedded mode at all (the split is the only mode).
3. Voice backends always compiled; runtime config toggles; Traefik
   HTTPRoute instead of Ingress; no UI probe of the voice service.
4. Dead server voice config removed outright.

## Known follow-ups (not done here)

- `Sec-WebSocket-Protocol` instead of `?token=` on `/ws` if a deployment
  needs the token out of proxy logs.
- Key list with `kid` headers instead of a single shared secret.
- Extract the WS/TTS handlers into a shared `nagent-voice-router` crate
  if a third consumer appears (currently only the voice service uses
  them, so there is nothing to drift).
