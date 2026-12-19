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
- **§5** architecture & reliability proposals.
- **§6** the single ranked backlog — the operative order.
- **§7** invariants (never regress).
- **§8** open decisions for the operator.

## 1. Foundation — LLM backend layer (any LLM, Strata first-class)

### 1.1 Strata / OpenAI-compatible gateway support

Deferred (pinned in code, `llm/anthropic.rs` `signature_delta` arm):
**Anthropic signature re-send** on follow-up turns — open decision
§8-11. Live-wire Strata verification is an operator runbook
(`docs/llm-configuration.md`).

## 2. Pillar A — dev harness

Goal: an AI (nagent's own agents or any external agent via the API)
drives development on the **user's** projects end-to-end: task in →
isolated run → patch + machine-checked results → draft PR → human
review → merge. Repo-internal DX stays out of scope.

### 2.1 Context features

**H6 — flagged, not v1 (L each).** Browser automation (Playwright-style
verify loop) stays flagged until the operator picks it up (§8). The
semantic codebase index (vector search over repos) is the third heavy
option; `local_grep` + project maps + BM25 cover the cheap 80%.
Marketplace / JetBrains / CLI parity is out of scope (single-binary
topology).

### 2.2 Harness product loop

- **HL4 — eval suite through the product API** (M–L):
  `harness/bench/*.json` fixtures + metrics; fixtures carry no real
  data. Scope (product API only vs in-repo bench tasks): §8-5.

### 2.3 Harness autonomy additions

- **HL7 — self-review before draft PR** (M). An automatic review pass
  over the run's diff: doc-sync check (AGENTS.md §5), tests + lint via
  the `verify_command`, findings appended to the PR draft description;
  the PR stays draft and human-approved.
- **HL8 — post-merge watcher** (S–M). Drain the merge webhook, watch
  the head CI (pure pass-through, like the run CI summary); on failure
  open an issue "revert?" — never an automatic revert.
- **HL9 — parallel attempts** (M). N worktrees per session
  (`sandboxes/chat_worktree.rs`), side-by-side diff view against each
  worktree's base (H3 checkpoints), the human picks the winner.
- **HL10 — per-ecosystem runbooks** (S). Templates shipped in the
  binary (cargo / deno / python / node) suggested by the project map
  (`project_maps`) on the first run of a sandbox.
- **HL12 — PR review mode** (M, new). An agent specialization that
  takes a PR number as input and produces a structured review (summary,
  per-file concerns, suggestions) using the existing `github_*` tools
  + the LLM. Complements HL7 (which reviews run diffs pre-PR); this
  reviews existing PRs from any source.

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
- **X14 — multi-modal input** (M, new): upload an image in chat
  (screenshot, diagram, photo) and forward it to a vision-capable
  provider. Complements vision-first (§3.2) on the inbound side.

### 3.2 Integrations breadth

- **Home Assistant** (`home-assistant-agent`): `ServiceDef`
  `home_assistant` (`url` + `access_token`); agents
  `ha_list_entities(domain?)`, `ha_get_state(entity_id)`,
  `ha_call_service(domain, service, data)`; SSRF reuses the
  `WEB_FETCH_ALLOW_PUBLIC` knob, default deny; setup probe validates
  URL + token and lists the entity registry for the UI dropdown.
- **Translate** (`translate-agent`): local or allow-listed external
  translation (LibreTranslate public API or the `translate` crate);
  plugs into the existing per-bubble TTS voice resolution.
- **Maps** (`maps-agent`): `maps_search(query, near?)` /
  `maps_directions(from, to, mode)` against OpenStreetMap (Nominatim +
  OSRM), no key, polite `User-Agent`, egress allow-list, Nominatim ToS
  compliance; optional static-map image returned fenced
  (`untrusted_output`) for the chat widget layer.
- **Vision first** (`vision_describe(image_url | upload_id)` forwarding
  to an Ollama vision-capable model); image **generation** stays out of
  scope (much larger lift).

§9 recommendation: **drop maps / Home Assistant / translate** (no
dev-harness value for this persona); keep **vision-first** (screenshot/
diagram understanding is dev-relevant).

### 3.3 Voice quality — TTS engine upgrade

- **Default candidate: Kokoro-82M** (Apache-2.0 code + weights, 82M
  params, CPU-feasible ~330 MB ONNX, French voices e.g. `ff_siwis`).
  Rust path: `ort` (already in the dep tree via `piper-rs`) +
  `misaki-rs` G2P (pure Rust, French). **Supply-chain rule: pin the
  exact HF revision + verify SHA-256** (upstream HF account was
  compromised; prefer the `onnx-community/` mirror).
- **Alternatives**: Supertonic 3 (best CPU speed, but archived +
  OpenRAIL-M weights — opt-in, flagged); MOSS-TTS-Nano (Apache-2.0,
  CPU realtime); Qwen3-TTS 0.6B/1.7B (GPU path, 3-s cloning + voice
  design, streaming — via the voice-service sidecar); **Piper stays
  the legacy fallback** (`engine = "piper"`). Excluded (NC weights):
  OmniVoice, XTTS v2, F5-TTS, Fish Speech, Higgs Audio; IndexTTS has
  no French.
- **Integration**: `crates/nagent-tts/src/kokoro.rs` behind a `kokoro`
  feature implementing `Synthesizer`; `TtsSection` gains `engine` enum
  (`piper | kokoro | sidecar`) + `sidecar_url`; `tts_routes.rs`
  dispatch; `scripts/download-kokoro-voices.sh` (pinned revision +
  sha256); unit + integration tests.
- **Benchmark gate before flipping the default**: fixed EN+FR set
  (~20 sentences each), assert Kokoro FR MOS ≥ Piper FR + 0.5 and CPU
  RTF ≥ 5x on the reference machine. Fallback: `engine = "piper"`
  stays selectable per deployment.
- Annex with full candidate comparison:
  `plans/1795942354379-tts-engine-alternatives.md`.

### 3.4 Surface breadth

- **N8 mobile pass** (M): wrapping tab bar, drawer sidebar, composer
  above the keyboard (`visualViewport`), touch actions outside
  Tasks/Blueprints.
- **PWA / install-to-home-screen** (M, needs operator sign-off
  §8-2): `manifest.webmanifest` + no-op service worker precaching the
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
  (§8-13 recommendation: default `Open` in v1).
- **X13 — outbound webhooks** (M, new): publish events (run finished,
  PR created, approval pending) to operator-configured URLs. Enables
  integration with external tools (Slack, Discord, ntfy, …). Reuses
  the egress client with per-host allowlists; HMAC signature optional
  per target.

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
- **C1 — migration squash** (S, new): 50+ migrations to date. Squash
  periodic — keep the last N + a schema snapshot — to accelerate
  builds and simplify migration code.

### 4.3 Big bets (quarter-scale, deferred)

Trust-zone split (agent-runner binary); binary-size program (the
`rust-embed` vendor JS + voice deps); sqlx compile-time macros.

## 5. Architecture & reliability proposals

### 5.1 AR1 — Circuit breaker on egress (new)

The shared egress client (`nagent-support/src/egress.rs`) has no
circuit breaker. When an external service (GitHub, Shortcut, MCP) is
down, every call waits the full timeout. Add a per-host circuit
breaker with half-open probe: open after N consecutive failures,
half-open after a cooldown, close on success. Reduces perceived
latency and load on failing services. Config: `[egress].circuit_breaker`
(failure threshold, cooldown secs).

### 5.2 AR2 — Graceful degradation on the tool loop (new)

When an upstream provider fails mid-stream (5xx, 429, connection
reset), the tool loop fails brutally. Add retry with exponential
backoff on retryable errors at round open (before any token is
streamed). Mid-stream failures still fail the round (partial tokens
already sent). Applicable in both Open and Strict privacy modes.
Config: `[llm].max_retries`, `[llm].retry_backoff_ms`.

### 5.3 AR3 — Per-agent Prometheus metrics (new)

Extend `/metrics` with per-agent counters and histograms:
`nagent_agent_invocations_total{agent,status}`,
`nagent_agent_duration_seconds{agent}`. Today only global run/approval
counters exist. Enables per-tool observability without log spelunking.

## 6. Ranked backlog (the single operative list)

Ordered for the operator persona: machine-checked quality gates and
observability first, consumer breadth last. P0 = start now.

| # | Item | Section | Effort | Why now |
| --- | --- | --- | --- | --- |
| 1 | **HL7 self-review + HL8 post-merge watcher** | §2.3 | M | Machine-checked quality gate before human review; post-merge signal |
| 2 | **X12 unified audit center** | §3.5 | M | "Why did the agent do that" — pure SRE auditability |
| 3 | **AR1 circuit breaker on egress** | §5.1 | S–M | Resilience on external service failures; low effort, high value |
| 4 | **AR2 graceful degradation on tool loop** | §5.2 | S–M | Retry on transient upstream errors; pairs with AR1 |
| 5 | **AR3 per-agent Prometheus metrics** | §5.3 | S | Per-tool observability; small increment on existing `/metrics` |
| 6 | **P1-5 privacy tiers + provider cascade** | §3.5 | M–L | Cascade/failover first, then `data_class` + `privacy_mode`; self-hosted trust differentiator |
| 7 | **Descriptor policy stage 2** | §4.2 | S–M | Reviewable security policy surface; quick win |
| 8 | **HL12 PR review mode** | §2.3 | M | Structured PR reviews; complements HL7 |
| 9 | **X13 outbound webhooks** | §3.5 | M | Event publication to external tools; extends the webhook subsystem |
| 10 | **Kokoro TTS** | §3.3 | M | Naturalness jump over Piper; benchmark gate + supply-chain pinning |
| 11 | **Frontend TS phase 0 + 3** | §4.1 | M | Typed wire contracts prevent UI drift; CI gate |
| 12 | **X14 multi-modal input** | §3.1 | M | Image upload in chat; dev-relevant (screenshots, diagrams) |
| 13 | **X11 user profile + PM3 digest-reflection** | §3.5 | S–M | Personalization + long-horizon memory coherence |
| 14 | **HL9 parallel attempts + HL10 runbooks** | §2.3 | M each | Parallel hypotheses; per-ecosystem defaults |
| 15 | **C1 migration squash** | §4.2 | S | Build speed + migration code simplification |
| 16 | **HL11 factory board** (defer/slim) | §2.4 | M | Solo operator: run view + gates already cover the daily loop |
| 17 | **HL4 eval suite** | §2.2 | M–L | Measure the harness end-to-end |
| 18 | **H6 heavy bets** (flagged) | §2.1 | L | Browser automation / semantic index; operator picks (§8) |
| 19 | **Breadth**: vision-first, X6 documents | §3.2–3.4 | M each | Dev-relevant breadth once core loops are solid |
| 20 | **N8 mobile / PWA** (sign-off gated) | §3.4 | M each | §8-2 |
| 21 | **Big bets**: trust-zone split, binary-size, sqlx macros | §4.3 | L | Quarter-scale |

Dropped per persona directive: maps, Home Assistant, translate (no
dev-harness value).

Out of scope by operator decision: repo DX — Makefile dev-loop targets,
CI gates (beyond the above), devcontainer, `docs/development.md`,
`.env.example`, quick-start observability, nextest.

## 7. Invariants (never regress)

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

## 8. Open decisions for the operator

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
8. Anthropic `signature_delta` re-send: schedule a round or keep
   deferred?
9. Shell necessity in the dev harness: keep the narrow allowlisted
   `local_exec` vs structured per-ecosystem runner tools
   (`cargo_test`, …)?
10. `privacy_mode = "strict"` as the deployment default, or opt-in?
    (P1-5 plan recommends `Open` as the v1 default.)
11. A "quiet hours" window where only urgent reminders fire?
12. AR1/AR2 config defaults: failure threshold, cooldown, retry count?
13. X13 outbound webhooks: HMAC signature mandatory or optional per
    target? Retry policy on delivery failure?
