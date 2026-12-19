# Consolidated plan — nagent: LLM backend, dev harness, everyday assistant

Single forward-looking plan. Landed work is not tracked here — the code
and `docs/architecture.md` are the record. Backlog-only convention:
when an item ships, it is removed from this file.

**Prioritization directive (operator):** the plan is ordered around two
product pillars — **(A) the AI dev harness** on the user's own projects
and **(B) the everyday personal assistant** — both backed by the **LLM
backend layer (§1)**. Engineering enablement (§4) serves the pillars,
never leads them.

**Operator persona:** an autonomous dev harness guided daily by a senior
software engineer + SRE assistant. What this persona values:
machine-checked quality gates, blast-radius control on every autonomous
dispatch, observability/auditability of every autonomous action,
provider health/failover. What it values less: consumer-assistant
breadth (maps, Home Assistant, translate), voice-command grammar,
multi-operator orchestration consoles.

## 0. Reading guide

- **§1** backend layer (any LLM, Strata first-class) — the foundation.
- **§2** pillar A — dev harness.
- **§3** pillar B — everyday assistant.
- **§4** engineering enablement (seams, frontend TS, config, big bets).
- **§5** the single ranked backlog — the operative order.
- **§6** invariants (never regress).
- **§7** open decisions for the operator.

## 1. Foundation — LLM backend layer (any LLM, Strata first-class)

### 1.1 Strata / OpenAI-compatible gateway support

Deferred (pinned in code, `llm/anthropic.rs` `signature_delta` arm):
**Anthropic signature re-send** on follow-up turns — open decision
§7-9. Live-wire Strata verification is an operator runbook
(`docs/llm-configuration.md`).

## 2. Pillar A — dev harness

Goal: an AI (nagent's own agents or any external agent via the API)
drives development on the **user's** projects end-to-end: task in →
isolated run → patch + machine-checked results → draft PR → human
review → merge. Repo-internal DX stays out of scope.

### 2.1 Context features

**H6 — flagged, not v1 (L each).** Browser automation (Playwright-style
verify loop) stays flagged until the operator picks it up (§7). The
semantic codebase index (vector search over repos) is the third heavy
option; `local_grep` + project maps + BM25 cover the cheap 80%.
Marketplace / JetBrains / CLI parity is out of scope (single-binary
topology).

### 2.2 Harness product loop

- **HL4 — eval suite through the product API** (M–L):
  `harness/bench/*.json` fixtures + metrics; fixtures carry no real
  data. Scope (product API only vs in-repo bench tasks): §7-5.

### 2.3 Harness autonomy additions

- **HL8 — post-merge watcher** (S–M). Drain the merge webhook, watch
  the head CI (pure pass-through, like the run CI summary); on failure
  open an issue "revert?" — never an automatic revert.
- **HL9 — parallel attempts** (M). N worktrees per session
  (`sandboxes/chat_worktree.rs`), side-by-side diff view against each
  worktree's base (H3 checkpoints), the human picks the winner.
- **HL10 — per-ecosystem runbooks** (S). Templates shipped in the
  binary (cargo / deno / python / node) suggested by the project map
  (`project_maps`) on the first run of a sandbox.

### 2.4 Factory board — graph + kanban operator console (HL11)

One surface where the factory pipeline is visible as a dependency graph
of work items: cards = work items backed by a real run/worktree/draft
PR, lanes = work streams, edges = blocked-by dependencies, derived
status (`todo/doing/blocked/review/done`) from run state + parked
approvals + CI, Graph/Board toggle, card drill-down into the run view,
autonomy badge over HL2 scoped grants. Dedicated plan:
`plans/1797437121000-factory-board-run-graph.md`. Recommendation:
defer or slim for a solo operator — the run view + gates already cover
the daily loop.

## 3. Pillar B — everyday personal assistant

### 3.1 Chat UX depth

- Housekeeping: settings search; CalDAV/email/X dashboards.

### 3.2 Integrations breadth

- **Vision first** (`vision_describe(image_url | upload_id)` forwarding
  to an Ollama vision-capable model); image **generation** stays out of
  scope (much larger lift).

§9 recommendation: **drop maps / Home Assistant / translate** (no
dev-harness value for this persona); keep **vision-first** (screenshot/
diagram understanding is dev-relevant).

### 3.3 Voice quality — TTS engine upgrade

- **Default candidate: Kokoro-82M** (Apache-2.0 code + weights, 82M
  params, CPU-feasible ~330 MB ONNX fp32 / ~86 MB q8 int8). **Supply-chain
  rule: pin the exact HF revision + verify SHA-256** (upstream HF account
  was compromised; prefer the `onnx-community/` mirror).
- **Language support** (8 languages, 54 voices): English US (20 voices,
  quality A–B+), English UK (8), Japanese (5), Mandarin Chinese (8),
  Spanish (3), **French (1 voice only: `ff_siwis`, graded B/B−)**,
  Hindi (4), Italian (~2), Brazilian Portuguese (~3). French is the
  weak spot — single voice, lower grade than top English voices.
- **Multi-platform G2P strategy**: `misaki-rs` (pure Rust port of
  misaki[fr]/misaki[en], Apache-2.0) is the **single G2P codebase**
  compiled for three targets — server (native), browser (WASM via
  `wasm-bindgen`), Android (NDK `.so`). One port, three platforms,
  no GPL dependency (espeak-ng is GPLv3, avoided). Alternatives
  evaluated and rejected for v1: MisakiSharpJS (C#→WASM, heavy
  toolchain, French support unverified —
  `github.com/thuongvovan/MisakiSharpJS`), ephone/eSpeak-NG WASM
  (GPLv3 license), Google LiteRT-LM FrenchG2p (C++ rule-based,
  possible v2 fallback).
- **Deployment tiers**:
  - **v1 (server-side)**: `crates/nagent-tts/src/kokoro.rs` behind
    a `kokoro` feature implementing `Synthesizer`; `ort` (already
    in dep tree via `piper-rs`) + `misaki-rs`; `TtsSection` gains
    `engine` enum (`piper | kokoro | sidecar`) + `sidecar_url`;
    `tts_routes.rs` dispatch; `scripts/download-kokoro-voices.sh`
    (pinned revision + sha256); unit + integration tests.
  - **v2 (browser, flagged)**: Kokoro ONNX via ONNX Runtime Web
    (WebGPU + WASM fallback) + `misaki-rs` compiled to WASM.
    Eliminates `nagent-voice-service` for TTS — zero server load,
    zero network latency for audio. Model cached in IndexedDB
    (~86 MB q8). Requires COOP/COEP headers for multi-thread WASM.
    Blocked on: `misaki-rs` WASM target + French G2P parity.
  - **Android (future, keep in mind)**: `misaki-rs` compiled as
    NDK `.so` + Kokoro ONNX via `onnxruntime-android` (prebuilt
    AAR exists: `ffmpegkit-maintained/kokoro-android`). Same G2P
    codebase as server/browser — no fragmentation.
- **Alternatives**: Supertonic 3 (best CPU speed, but archived +
  OpenRAIL-M weights — opt-in, flagged); MOSS-TTS-Nano (Apache-2.0,
  CPU realtime); Qwen3-TTS 0.6B/1.7B (GPU path, 3-s cloning + voice
  design, streaming — via the voice-service sidecar); **Piper stays
  the legacy fallback** (`engine = "piper"`). Excluded (NC weights):
  OmniVoice, XTTS v2, F5-TTS, Fish Speech, Higgs Audio; IndexTTS has
  no French.
- **Benchmark gate before flipping the default**: fixed EN+FR set
  (~20 sentences each), assert Kokoro FR MOS ≥ Piper FR + 0.5 and CPU
  RTF ≥ 5x on the reference machine. Fallback: `engine = "piper"`
  stays selectable per deployment.
- Annex with full candidate comparison:
  `plans/1795942354379-tts-engine-alternatives.md`.
- Implementation plan:
  `plans/1797500000003-implementation-kokoro-tts.md`.

### 3.4 Surface breadth

- **N8 mobile pass** (M): wrapping tab bar, drawer sidebar, composer
  above the keyboard (`visualViewport`), touch actions outside
  Tasks/Blueprints.
- **PWA / install-to-home-screen** (M, needs operator sign-off
  §7-2): `manifest.webmanifest` + no-op service worker precaching the
  static assets, `beforeinstallprompt` once per session, standalone
  mode hides the browser chrome.
- **X6 documents first-class tab** (M, with preview) on top of
  `read_with_request`.

### 3.5 Proactive assistant + trust additions

- **PM3 fragment — reflect over PM2 session digests**: session digests
  exist; the reflection / adjudication pass over them is still
  deferred.
- **X11 — user profile** (S–M): an editable persona (language,
  verbosity, style, working hours) injected into the system prompt.
- **X12 — unified audit center** (M): a read-only UI over
  `auth_events`, `tool_permissions`, runs, approvals and
  `webhook_events` — "why did the agent do that", per autonomous
  action. Observability only (AGENTS.md §9).
- **B6 — privacy tiers + provider routing** (M–L): every agent
  declares `data_class = public | personal | sensitive`; with
  `privacy_mode = "strict"`, any round touching a `sensitive` tool is
  routed to a trusted provider and egress stays allow-listed. Provider
  cascade with health checks + failover respecting the tiers. Detailed
  plan: `plans/1797412478194-privacy-tiers-provider-cascade.md`
  (§7-11 recommendation: default `Open` in v1).
- **X13 — outbound webhooks** (M, new): publish events (run finished,
  PR created, approval pending) to operator-configured URLs. Enables
  integration with external tools (Slack, Discord, ntfy, …). Reuses
  the egress client with per-host allowlists; HMAC signature optional
  per target. Implementation plan:
  `plans/1797500000002-implementation-x13-outbound-webhooks.md`.

## 4. Engineering enablement (serves the pillars)

### 4.1 Frontend TypeScript migration

Deno-only toolchain (no node/npm, no Vite, no SFC): TS sources under
`crates/nagent-server/ui/src/` (never served), transpiled by
esbuild-via-Deno, emitted JS **committed** at the same path under
`src/static/` so `rust_embed`, the ETag serving contract and
`tests/static_assets.rs` are untouched.

Narrowed scope: **phase 0 (CI gate: `ui:check` + freshness) + phase 3
(wire-contract `types.ts`) only**. Mass conversion of the legacy JS
files stays not-worth-it. Annex with full detail:
`plans/1796633920624-frontend-vue-typescript.md`.

### 4.2 Maintainability bundle

- **Descriptor policy stage 2** (S–M): `requires_confirmation`
  descriptor-driven (declarative baseline on the descriptor; the
  argument-aware gates — `web_fetch`, `local_exec`, the GitHub account
  pickers — keep their trait refinement on top).

### 4.3 Big bets (quarter-scale, deferred)

Trust-zone split (agent-runner binary); binary-size program (the
`rust-embed` vendor JS + voice deps); sqlx compile-time macros.

## 5. Ranked backlog (the single operative list)

Ordered for the operator persona: machine-checked quality gates and
observability first, consumer breadth last. P0 = start now.

| # | Item | Section | Effort | Why now |
| --- | --- | --- | --- | --- |
| 1 | **X12 unified audit center** | §3.5 | M | "Why did the agent do that" — pure SRE auditability |
| 2 | **P1-5 privacy tiers + provider cascade** | §3.5 | M–L | Cascade/failover first, then `data_class` + `privacy_mode`; self-hosted trust differentiator |
| 3 | **Descriptor policy stage 2** | §4.2 | S–M | Reviewable security policy surface; quick win |
| 4 | **X13 outbound webhooks** | §3.5 | M | Event publication to external tools; extends the webhook subsystem. Impl: `plans/1797500000002-implementation-x13-outbound-webhooks.md` |
| 5 | **Kokoro TTS** | §3.3 | M | Naturalness jump over Piper; benchmark gate + supply-chain pinning. Impl: `plans/1797500000003-implementation-kokoro-tts.md` |
| 6 | **Frontend TS phase 0 + 3** | §4.1 | M | Typed wire contracts prevent UI drift; CI gate |
| 7 | **X11 user profile + PM3 digest-reflection** | §3.5 | S–M | Personalization + long-horizon memory coherence |
| 8 | **HL8 post-merge watcher + HL9 parallel attempts + HL10 runbooks** | §2.3 | M each | Post-merge signal; parallel hypotheses; per-ecosystem defaults |
| 9 | **HL11 factory board** (defer/slim) | §2.4 | M | Solo operator: run view + gates already cover the daily loop |
| 10 | **HL4 eval suite** | §2.2 | M–L | Measure the harness end-to-end |
| 11 | **H6 heavy bets** (flagged) | §2.1 | L | Browser automation / semantic index; operator picks (§7) |
| 12 | **Breadth**: vision-first, X6 documents | §3.2–3.4 | M each | Dev-relevant breadth once core loops are solid |
| 13 | **N8 mobile / PWA** (sign-off gated) | §3.4 | M each | §7-2 |
| 14 | **Big bets**: trust-zone split, binary-size, sqlx macros | §4.3 | L | Quarter-scale |

Dropped per persona directive: maps, Home Assistant, translate (no
dev-harness value).

Out of scope by operator decision: repo DX — Makefile dev-loop targets,
CI gates (beyond the above), devcontainer, `docs/development.md`,
`.env.example`, quick-start observability, nextest.

## 6. Invariants (never regress)

- AGENTS.md §6: no credential in any error path, log, UI status line,
  or audit row; `redact_command`/`redact_argv` mandatory for new wire
  clients; `echo_on_edit = false` for secret fields.
- AGENTS.md §7 / product invariant: the agent never pushes and never
  merges; harness PRs are always draft; commits in autonomous runs only
  on explicit user instruction; the `head` branch is human-pushed.
- AGENTS.md §9: no HTTP route dispatches to an agent by name; agents
  are invoked in-process only by the tool loop and the blueprint
  runtime; panels are observability surfaces only.
- Fail-closed allowlists everywhere (egress SSRF, integration hosts,
  `local_fs` roots, email recipients, MCP hosts); `rest` must never
  become the untrusted-fetch path — `egress` stays exclusive.
- Untrusted-input fences on all external content fed to the LLM:
  webhook payloads, PR diffs, @-mention contents, rules files, project
  memory blocks, re-injected reasoning.
- Per-user scoping of every table/route/agent call; audit rows carry
  names/statuses/outcomes only; a foreign session id is an
  indistinguishable 403/404.
- Provider fail-open on reasoning params: unknown model + reasoning
  request → drop the parameter, log debug, never 400 the user.
- Voice service stays stateless, JWT-gated, concurrency-capped.
- Zero-warning build; `cargo fmt`, `clippy`, `audit` clean (AGENTS.md
  §2); English-only content (§1); docs synced in the same commit for
  any build/runtime/config change (§5); zero comments in JS/CSS/HTML
  (§4).
- The e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`,
  `chat_sessions_cross_user_e2e.rs`, blueprints, voice integration,
  static assets) are the contract and stay green through every refactor.
- Checkpoint/restore stays local git verbs only, never pushed; archive
  ≠ delete.
- Queue editing never loses a message silently.
- The LLM may write a skill only when the user explicitly asks, and
  `save_skill` allows no session-wide or permanent "always allow".
- Autonomy stays inside the HL2 rails: writes never L3, `email_send`
  always-ask, never an automatic push / merge / revert; every
  autonomous action is auditable and revocable by the user.
- With `privacy_mode = "strict"`, no `data_class = "sensitive"` payload
  leaves the instance: trusted provider for such rounds, egress
  allowlist unchanged.
- Headless-ingested memory / project memory stays fenced and passes the
  redaction scan (AGENTS.md §6).

## 7. Open decisions for the operator

1. TS migration timing relative to new panels (X6); Vite+SFC revisit
   trigger (> 40 components / unreadable `h()` templates).
2. PWA and vendor-out-of-embed need sign-off.
3. Trust-zone split: after the run model proves itself (§2).
4. Cross-user/shared blueprints and schedules: out of v1 (confirm).
5. HL4 eval scope: product API only, or also in-repo bench tasks?
6. Cross-session message search as follow-up (BM25 over
   `chat_messages`)? Auto-archive policy?
7. Kokoro: flip the engine default after the MOS gate passes?
   Supertonic 3 / MOSS-TTS-Nano license acceptability for opt-in use?
8. Browser TTS (v2, §3.3): invest in `misaki-rs` WASM target to
   eliminate `nagent-voice-service` for TTS, or keep server-side
   only? Blocked on French G2P parity in WASM.
9. Anthropic `signature_delta` re-send: schedule a round or keep
   deferred?
10. Shell necessity in the dev harness: keep the narrow allowlisted
    `local_exec` vs structured per-ecosystem runner tools
    (`cargo_test`, …)?
11. `privacy_mode = "strict"` as the deployment default, or opt-in?
    (P1-5 plan recommends `Open` as the v1 default.)
12. A "quiet hours" window where only urgent reminders fire?
13. X13 outbound webhooks: HMAC signature mandatory or optional per
    target? Retry policy on delivery failure?
