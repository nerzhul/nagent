# Consolidated global plan — nagent: LLM backend (Strata-capable), dev harness, everyday assistant

Status: written 2026-12-14 against HEAD `09b4832`. This file is the
**single consolidated plan** superseding the source plans listed
in §8. Deduplication ran on 2026-12-14 per operator instruction:
fully absorbed plans were deleted, the others reduced to annexes
(dispositions in §8); originals remain recoverable from the git
history. Backlog-only convention applies — landed items are deleted
from the plans entirely. Landed-item pruning ran again on
2026-12-16: bridge removal (`1797412900000`) deleted — implemented;
§4.3 / P2-5 reduced to the remaining quick wins (S–M). Same day,
typed ports landed (`204eede` + `9ea4349`): the §2.5 plan
(`1797432465368`) is deleted, §2.5 itself removed (canonical record:
`docs/blueprints.md` « Typed ports »), and the §2.4 skill-ref landed —
section numbering below is kept stable for cross-references (§2.4 /
§2.5 are intentional gaps). The dev loop (P0-1: HL1 + HL2 scoped
grants + the `[blueprints]` skill ref) landed 2026-12-16 as well: the
P0-1 row is deleted, §2.3 reduced to HL3–HL5, and the per-task
`auto_create_draft_pr` toggle is rejected by the operator (PR creation
stays a human-gated blueprint output node; §7-6 records the decision).
Still 2026-12-16: P1-2 landed (HL3 run observability + HL5 checkpoint
UI) — the P1-2 row is deleted and §2.3 reduced to HL4; and PM3 (memory
consolidation core) landed — §3.5's PM3 is reduced to its remaining
PM2-digest-reflection fragment and the P2-9 row to X11 + that fragment.
Also 2026-12-17: the P2-5 quick wins landed (dead-code removal,
katex/highlight lazy-load, descriptor-policy stage 1) and the db-marker
question (§7-3) is resolved keep-status-quo — §4.3 / P2-5 now holds
only the `requires_confirmation` descriptor stage 2.

Review pass 2026-12-17 (§9): all seven `.kilo/plans` files re-read
against the code. The per-provider wire-rules plan (`1797532119304`)
landed (`38b5f59` + `06fc54c`) and joins the §8 crosswalk; §7-8 and
§7-9 are resolved (§9.3). Per operator directive the §5 backlog is
re-weighted for the operator persona — **an autonomous dev harness
guided daily by a senior software engineer + SRE assistant**:
machine-checked quality gates, blast-radius control and
observability/auditability of autonomous runs first; consumer-assistant
breadth last. Item IDs stay stable for cross-references; the operative
order is §9.2.

**Prioritization directive (operator, 2026-12-14):** the plan is
ordered around the two product pillars — **(A) the AI dev harness** on
the user's own projects and **(B) the everyday personal assistant** —
both **backed by the LLM backend layer (§1)**, which must treat Strata
(and any OpenAI-compatible gateway) as a first-class citizen.
Engineering enablement (§4) serves the pillars, never leads them.
Re-weighting vs the old roadmap §8: pillar items and the backend layer
move up; pure maintainability items (config unification, frontend TS)
move down one rank.

## 0. Orientation

### 0.1 Reading guide

- **§1** backend layer (any LLM, Strata first-class) — the foundation
  both pillars stand on.
- **§2** pillar A — dev harness (context features, project memory,
  intake→draft-PR loop, autonomy rails, blueprints).
- **§3** pillar B — everyday assistant (chat UX depth, integrations,
  voice quality, surface breadth).
- **§4** engineering enablement (seams, frontend TS, config, big bets).
- **§5** the single ranked backlog P0–P3. **§6** invariants.
- **§7** open decisions. **§8** source-plan crosswalk + H-numbering
  crosswalk.

## 1. Foundation — LLM backend layer (any LLM, Strata first-class)

### 1.1 Strata / OpenAI-compatible gateway support

Deferred (pinned in code, `llm/anthropic.rs` `signature_delta` arm):
**Anthropic signature re-send** on follow-up turns — open decision
§7-16. Live-wire Strata verification is an operator runbook
(`docs/llm-configuration.md`).

## 2. Pillar A — dev harness

Goal (unchanged): an AI (nagent's own agents or any external agent via
the API) drives development on the **user's** projects end-to-end:
task in → isolated run → patch + machine-checked results → draft PR →
human review → merge. Repo-internal DX stays out of scope (operator
decision 2026-12-21).

### 2.1 Context features (Kilo-Code-inspired; IDs from plan `1797985400000`)

**H6 — flagged, not v1 (L each).** Browser automation (Playwright-style
verify loop) stays flagged until the operator picks it up (§7). The
semantic codebase index (vector search over repos) is the third heavy
option; `local_grep` + project maps + BM25 cover the cheap 80%.
Marketplace / JetBrains / CLI parity is out of scope (single-binary
topology).

### 2.2 Project memory — PM2 digests + browsing (S–M)

Session digests (auto at
compaction/archive, or an on-demand "summarize this session" tool)
stored as `kind = digest` entries with `source_session_id`; the X5
memory browser grows a projects tab (personal + project memories,
search/edit/forget); confidence decay; optional export of a project's
memory to a human-inspectable file (read-only convenience — the DB
stays the store of record; in-repo `.nagent/memory.md` as a primary
store is rejected: multi-user leakage via git, commit requirements,
worktree conflicts).

### 2.3 Harness product loop (roadmap §5; IDs renamed HL to avoid the H-collision — see §8 crosswalk)

HL1 (intake → draft-PR loop: PR creation is the human-gated
`github_create_pr` output node of the graph, `draft: true` hardcoded —
the per-task `auto_create_draft_pr` toggle **rejected by the operator
2026-12-16**, autonomy over the step comes later through the HL2
scoped-grant machinery, never a task flag), HL2 (headless safety
rails + the HL2 scoped-grant machinery — dormant in v1: no product
surface creates scoped grants yet; the schedule autonomy levels (l3)
and the factory board HL11 wire into), HL3 (run observability: run ids
in the lifecycle logs, `/metrics`, the per-run CI link surfaced in the
run view) and HL5 (checkpoint UI: run list, test output, one-click
approve, diff preview in the run view) **all landed 2026-12-16** — the
canonical record is `docs/blueprints.md` + `docs/architecture.md`.
What remains of the loop:

- **HL4 — eval suite through the product API** (M–L):
  `harness/bench/*.json` fixtures + metrics; fixtures carry no real
  data. Scope (product API only vs in-repo bench tasks): §7-7.

### 2.6 Autonomy extension (roadmap §3.3)

**Landed 2026-12-17** (dedicated plan `1797490828000-autonomy-triggers.md`
deleted after implementation — recoverable from git history): the
webhook→runs drain + `webhook_bindings`, the polling monitors
(`github_prs` kind) and the settings-export completeness all shipped.
See `docs/webhooks.md` « Draining into runs » and `docs/monitors.md`.

1. Drain `webhook_events` into runs (event-driven review; the receiver
   only enqueues today).
2. Polling monitors with persisted cursors (nearly free thanks to the
   GitHub L2 ETag cache).
3. Schedules into the settings export (today only
   preferences/integrations/blueprints/tasks are covered).

### 2.7 Harness autonomy additions (HL6–HL10) — proposed 2026-12 architecture review

- **HL6 — spec-first loop** (M–L). **Landed 2026-12-17** (dedicated
  plan `1797495944528-hl6-spec-first-loop.md` deleted after
  implementation — the living reference is `docs/specs.md`): intake
  produces a spec document in the attached sandbox
  (`.nagent/specs/<id>.md`, versioned with the repo), then plan →
  tasks; each transition is a human gate and the chat auto-switches to
  Plan mode (H4) at each step. The session worktree is bootstrapped on
  the first write (Plan mode cannot run the Act-mode
  `local_git_worktree`), and the Plan-mode block routes feature work
  through the loop.
- **HL7 — self-review before draft PR** (M). An automatic review pass
  over the run's diff: doc-sync check (AGENTS.md §5), tests + lint via
  the H7 `verify_command`, findings appended to the PR draft
  description; the PR stays draft and human-approved (HL1).
- **HL8 — post-merge watcher** (S–M). Drain the merge webhook (§2.6),
  watch the head CI (pure pass-through, like the run CI summary); on
  failure open an issue "revert?" — never an automatic revert.
- **HL9 — parallel attempts** (M). N worktrees per session
  (`sandboxes/chat_worktree.rs`), side-by-side diff view against each
  worktree's base (H3 checkpoints), the human picks the winner.
- **HL10 — per-ecosystem runbooks** (S). Templates shipped in the
  binary (cargo / deno / python / node) suggested by the project map
  (`project_maps`, migration `0033`) on the first run of a sandbox.

### 2.8 Factory board — graph + kanban operator console (HL11, proposed 2026-12-16)

Proposed after the operator reviewed a reference agent-orchestration
board (swimlanes, DAG dependency edges, status badges, agent chips,
autonomy badge, zoom). One surface reproducing that UI family for the
factory: cards = work items backed by a real run/worktree/draft PR,
lanes = work streams, edges = blocked-by dependencies, derived status
(`todo/doing/blocked/review/done`) from run state + parked approvals +
CI, Graph/Board toggle, card drill-down into the HL5 run view, autonomy
badge over HL2 scoped grants. Dedicated plan (phases 0–3, M):
`.kilo/plans/1797437121000-factory-board-run-graph.md`; proposed slot
P2-8, operator ranking pending.

## 3. Pillar B — everyday personal assistant

### 3.1 Chat UX depth (S each unless noted)

- **X2** — agent catalog, **read-only** (names, descriptions, flags,
  schema from `/v1/agents*`; no invoke — AGENTS.md §9 is absolute).
- **X8** — per-tool-entry Retry button posting a `[RETRY:tool_call_id]`
  sentinel intercepted by the chat route (extends
  `parse_decision_prefix`, mirrors the approval-decision plumbing) +
  inline citations footer for `web_fetch` (walk the `tool_result` SSE
  frames already in scope; `[1] [2]` list at the bottom of the prose).
- **X9** — per-session model/temp override + latency/token meter from
  the SSE usage fields.
- **A3** — system prompt presets library: sidebar of named presets
  (Concise translator / SRE copilot / Code reviewer / …) shipped in the
  binary (`static/prompts/*.md`), operator-extensible via
  `[llm].prompt_presets_dir`.
- **A6** — pinned/starred messages: star icon per bubble, "Pinned"
  section atop `#chat-messages`, per-session, localStorage
  (`nagent.chat.pins.<session_id>`) now, server table later.
- **C2** — voice command grammar: client-side regex intent classifier
  on the partial transcript ("stop", "nouvelle conversation", "efface",
  "envoie") bypassing the submit path, calling the same handlers as the
  keyboard shortcuts.
- **C4** — push-to-talk toggle (Settings → Audio: click vs hold-Space;
  `keydown`/`keyup` + `preventDefault` so focus stays in the input).
- Housekeeping: settings search; CalDAV/email/X dashboards.

(Old catalogue items folded in: B4 history-search merges into X1
phase 3 + the PM2 digests; C6 tool-retry merges into X8; A4
in-session search merges into X1 phase 3.)

### 3.2 Integrations breadth (M each unless noted)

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
### 3.3 Voice quality — TTS engine upgrade (plan `1795942354379`)

- **Default candidate: Kokoro-82M** (Apache-2.0 code + weights, 82M
  params, CPU-feasible ~330 MB ONNX, French voices e.g. `ff_siwis`,
  TTS Arena #1 Jan 2026). Rust path proven: `ort` (already in the dep
  tree via `piper-rs` → `ort-sys`, no `deny.toml` change) +
  `misaki-rs` G2P (pure Rust, French) + the `kokoro-rs` CLI precedent.
  **Supply-chain rule: pin the exact HF revision + verify SHA-256**
  (hexgrad's HF account was compromised Nov 2026; prefer the
  `onnx-community/` mirror; mirror weights into own storage for
  production).
- **Alternatives**: Supertonic 3 (best CPU speed, expression tags, but
  archived Sept 2026 + OpenRAIL-M weights — opt-in, flagged);
  MOSS-TTS-Nano (Apache-2.0, CPU realtime, license-clean
  alternative); Qwen3-TTS 0.6B/1.7B (GPU path, 3-s cloning + voice
  design, streaming — via the voice-service sidecar:
  `[tts] engine = "sidecar"`, `sidecar_url`); **Piper stays the legacy
  fallback** (`engine = "piper"`; upstream moved to GPL-3.0
  `piper1-gpl`, old MIT weights still usable). Excluded (NC weights):
  OmniVoice, XTTS v2, F5-TTS, Fish Speech, Higgs Audio; IndexTTS has
  no French.
- **Integration**: `crates/nagent-tts/src/kokoro.rs` behind a `kokoro`
  feature implementing `Synthesizer` (voices discovered from `*.bin`
  in `model_dir/voices`, one shared ONNX session, 24 kHz mono f32
  `SynthOutput`); `TtsSection` gains `engine` enum (`piper | kokoro |
  sidecar`) + `sidecar_url` + `VOICE_TTS_*` env; `tts_routes.rs`
  dispatch (sidecar forwards `POST /v1/audio/speech`, browser contract
  unchanged); `scripts/download-kokoro-voices.sh` (pinned revision +
  sha256); unit + integration tests (engine dispatch, sidecar mock,
  fake-voices discovery).
- **Benchmark gate before flipping the default**: fixed EN+FR set
  (~20 sentences each), assert Kokoro FR MOS ≥ Piper FR + 0.5 and CPU
  RTF ≥ 5x on the reference machine; numbers recorded in the PR.
  Fallback: `engine = "piper"` stays selectable per deployment.
- **Whisper worker pool** (P1-7 D2, optional): the single-mutex
  serialization (`stt-core/src/whisper_backend.rs`) becomes a small
  pool; service stays stateless + JWT-gated + concurrency-capped. Do
  it only if the mutex is measurable in the voice e2e timings.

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

### 3.5 Proactive assistant + trust additions — proposed 2026-12 architecture review

- **L3 — mail/calendar triage as drafts only** (M):
  `email_draft_reply` returns a draft, never sends (`email_send` stays
  pinned always-ask); `caldav_suggest_slots` proposes, writes only on
  confirm. Proactive without autonomous side effects.
- **PM3 fragment — reflect over PM2 session digests**: the
  consolidation core (semantic dedup, LLM contradiction adjudication,
  confidence decay) **landed 2026-12-16** as the opt-in
  `[consolidation]` job (fail-closed; `docs/architecture.md`); this
  digest-reflection piece remains, blocked on PM2 (§2.2, not
  implemented — there are no digests to reflect over yet).
- **X11 — user profile** (S–M): an editable persona (language,
  verbosity, style, working hours) injected into the system prompt and
  feeding the A3 presets.
- **X12 — unified audit center** (M): a read-only UI over
  `auth_events`, `tool_permissions`, runs, approvals and
  `webhook_events` — "why did the agent do that", per autonomous
  action. Observability only (AGENTS.md §9).
- **B6 — privacy tiers + provider routing** (M–L): every agent
  declares `data_class = public | personal | sensitive`; with
  `privacy_mode = "strict"`, any round touching a `sensitive` tool is
  routed to a local-only provider and egress stays allow-listed.
  Provider cascade with health checks + failover respecting the tiers.
  The core self-hosted trust differentiator (§7-18 decides the
  default). Detailed implementation plan written 2026-12-16:
  `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md`
  (phases 1–3, fail-closed UX, the three detection points incl. the
  history-replay scan; §7-18 recommendation: default `Open` in v1).

## 4. Engineering enablement (serves the pillars)

### 4.1 Seams (plan `1797854640000` P1-7, workstream D)

- **D2 — whisper worker pool**: see §3.3 (optional, separate commit).

### 4.2 Frontend TypeScript migration (plan `1796633920624`)

Deno-only toolchain (no node/npm, no Vite, no SFC, no vue-tsc, no
`build.rs` invocation): TS sources under `crates/nagent-server/ui/src/`
(never served), transpiled by esbuild-via-Deno (`npm:esbuild`, pinned
in `deno.json` + committed `deno.lock`, `--format=esm --target=es2022
--alias:vue=/static/vendor/vue/vue.esm-browser.prod.js
--external:/static/*`, comments stripped), emitted JS **committed** at
the same path under `src/static/` so `rust_embed`, the ETag serving
contract and `tests/static_assets.rs` are untouched.

- **Phase 0** (foundations, zero served-byte change): root `deno.json`
  + `deno.lock`; `vendor/vue/vue.d.ts` (vue@3.5.47 types) +
  `vendor/MANIFEST.json` entry; `ui:check` / `ui:lint` / `ui:fmt`
  tasks; Makefile `ui-check` / `ui-build` / `test-ui`; CI job (single
  Deno binary; freshness gate `ui:build && git diff --exit-code`);
  doc sync (`docs/architecture.md`, new `docs/frontend.md`).
- **Phase 1**: transpile pipeline + one pilot leaf component
  (`chat-model-combo` or `record-button-view`); layering script
  forbids served files importing `ui/src/`.
- **Phase 2**: all new components in TS; existing files convert one
  per PR (`// @ts-check` on touched JS); `vue-components.js` becomes
  typed `defineComponent`.
- **Phase 3**: `ui/src/types.ts` wire contract (SSE shapes, `/api/me`,
  `/api/features`, tool payloads) consumed by components and the
  `scripts/verify-*.ts` Deno tests (which import the `.ts` sources
  directly — testing the source IS testing the artifact, given
  `erasableSyntaxOnly`); source-grep assertions migrate to behavioral
  tests only with explicit user agreement.
- Revisit trigger for Vite + SFC: > 40 components or unreadable `h()`
  template logic (§7-1).

### 4.3 Maintainability bundle (medium)

Landed 2026-12-17 (P2-5 quick wins; §4.3 reduced to the remaining
fragment per the backlog convention): the
dead-code removal (28 `#[allow(dead_code)]` sites → 2, both carrying
explicit justification comments; the two session-scoped in-memory
stores — `PermissionStore` / `DiscoveredTools` — now clear through
the chat-session delete cascade instead of retaining dead entries),
the katex/highlight lazy-load (`static/vendor-lazy.js` fetches each
vendor on the first rendered content that needs it — math
delimiters / code blocks — and the render paths re-decorate once the
load settles; the eager `<script>`/`<link>` tags are gone from
`index.html`), and descriptor policy stage 1 (`untrusted_output` is
declared on the `agent_descriptor!` registration — `untrusted: false`
arm — the trait impl reads `Self::DESCRIPTOR.untrusted_output`, and
`descriptor_table_tests` locks declaration vs enforcement for every
table agent; the manually-pushed agents keep their hand-written
impls).

Remaining: descriptor policy stage 2 — `requires_confirmation`
descriptor-driven (declarative baseline on the descriptor; the
argument-aware gates — `web_fetch`, `local_exec`, the GitHub account
pickers — keep their trait refinement on top; S–M after stage 1).

### 4.4 Big bets (quarter-scale, deferred until the run model proves
itself — §7-4)

Trust-zone split (agent-runner binary); binary-size program (the
`rust-embed` ~7 MB vendor JS + voice deps); sqlx compile-time macros
(today ~352 runtime `sqlx::query`, 0 macros).

## 5. Ranked backlog (the single list)

Criterion, re-weighted 2026-12-14 toward the operator directive:
**pillars first** (dev harness, everyday assistant) on top of the
LLM/Strata backend; within pillars, tokens/context saved per dev
session and wall-clock turns avoided ÷ effort. P0 = start now.
Rank order re-weighted again 2026-12-17 (persona directive, §9.2) —
item IDs stay stable for cross-references; the operative order is
§9.2, this table keeps the 2026-12-14 ranking for the record.

| Rank | Item | Pillar | Why now | Effort |
| --- | --- | --- | --- | --- |
| **P1-5** | Privacy tiers: `data_class` per agent + `privacy_mode` + provider cascade respecting tiers (§3.5 B6) — detailed plan: `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md` (2026-12-16) | B/§1 | Self-hosted trust: sensitive data never leaves the instance in strict mode; foundation for the P2 autonomy items | M–L |
| **P1-7** | Server-side tool-arg validation against `parameters_schema` before dispatch (§1.3) | §1 | Anti-hallucinated args; generalizes the MCP `sanitize_args` pattern to every agent | S–M |
| **P2-1** | Chat UX depth bundle: X2, X8, X9, A3, A6, C2, C4 (§3.1) | B | Depth in the main panels, S each | S×7 |
| **P2-2** | Kokoro TTS spike → integration, benchmark gate (§3.3) | B | Naturalness jump over Piper, FR included | M |
| **P2-3** | PM2 digests + X5 memory browser with projects tab (§2.2) | A/B | Memory browsing + cross-session handoff | S–M |
| **P2-4** | Frontend TS phases 0–1 (§4.2) | §4 | Foundations for safe UI growth (pilot component + CI gates) | M |
| **P2-5** | Descriptor policy stage 2: `requires_confirmation` descriptor-driven (§4.3 — dead-code / katex-lazy / db-markers landed 2026-12-17) | §4 | Reviewable security policy, continued | S–M |
| **P2-6** | HL7 self-review before draft PR + HL8 post-merge watcher (§2.7) | A | Machine-checked quality gate + post-merge signal, never auto-revert | M |
| **P2-7** | L3 mail/calendar triage as drafts only — `email_draft_reply`, `caldav_suggest_slots` (§3.5) | B | Proactive triage without autonomous sends | M |
| **P2-8** | HL11 factory board: graph + kanban over factory tasks — lanes, DAG deps, derived status, gates + autonomy badges (§2.8) | A | Operator console for pillar A; subsumes the HL5 run list | M |
| **P2-9** | X11 user profile + the PM3 digest-reflection fragment (§3.5; the PM3 consolidation core landed 2026-12-16) | B | Long-horizon memory that stays coherent + personalization | S–M |
| **P2-10** | X12 unified audit center + HL9 parallel attempts + HL10 ecosystem runbooks (§2.7, §3.5) | A/B | Auditability, parallel hypotheses, per-ecosystem defaults | M each |
| **P3-1** | HL4 eval suite through the product API | A | Measure the harness end-to-end | M–L |
| **P3-2** | H6 heavy bets: browser automation / semantic index (§2.1) | A | Flagged — operator picks (§7) | L |
| **P3-3** | Breadth: HA/translate/maps/vision, X6 documents, N8 mobile, PWA, theme/settings housekeeping (§3.2–3.4) | B | Breadth once the core loops are solid | M each |
| **P3-4** | TS phases 2–3; trust-zone split; binary-size program; sqlx macros (§4) | §4 | Quarter-scale maintainability/security | L |

### 5.1 Focus order

P0-1 (the dev loop: intake → draft PR behind human checkpoints + the
HL2 scoped-grant machinery) and P1-2 (HL3 run observability + HL5
checkpoint UI) landed 2026-12-16, and P1-4 (webhook→runs drain +
polling monitors + settings-export completeness, §2.6) and P1-6 (HL6
spec-first loop, §2.7) landed 2026-12-17 — the focus order starts at
P1-5.

The frontend TS migration (P2-4 / P3-4, §4.2) stays where it is: its
reliability payoff is concentrated in **phase 0** (the `ui:check` CI
gate) + **phase 3** (the wire-contract `types.ts`), *not* in converting
all 89 legacy JS files, so it is not worth promoting ahead of the
pillars. See the chiffrage in the operator thread.

P1-5 (privacy tiers) is the trust foundation for the P2 autonomy
items (L3): schedule it inside P1, not after. **2026-12-17 review
(§9.2) supersedes this focus order**: the operative sequence starts
at P1-7 (tool-arg validation), then P2-6 (HL7+HL8), then X12 (audit
center, split out of P2-10), then P1-5 reframed (provider
cascade/failover first).

Out of scope by operator decision (2026-12-21): repo DX — Makefile
dev-loop targets, CI gates (beyond the ones above), devcontainer,
`docs/development.md`, `.env.example`, quick-start observability,
nextest.

## 6. Invariants (never regress)

- AGENTS.md §6: no credential in any error path, log, UI status line,
  or audit row; `redact_command`/`redact_argv` mandatory for new wire
  clients (and for the PM1 store-write scan); `echo_on_edit = false`
  for secret fields.
- AGENTS.md §7 / product invariant: the agent never pushes and never
  merges; harness PRs are always draft; commits in autonomous runs only
  on explicit user instruction; the `head` branch is human-pushed.
- AGENTS.md §9: no HTTP route dispatches to an agent by name; agents
  are invoked in-process only by the tool loop and the blueprint
  runtime; panels are observability surfaces only (X2 is read-only).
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
  request → drop the parameter, log debug, never 400 the user;
  Anthropic `max_tokens` stays above `thinking.budget_tokens`.
- Voice service stays stateless, JWT-gated, concurrency-capped.
- Zero-warning build; `cargo fmt`, `clippy`, `audit` clean (AGENTS.md
  §2); English-only content (§1); docs synced in the same commit for
  any build/runtime/config change (§5); zero comments in JS/CSS/HTML
  (§4); `[hidden]` specificity + Vue mount-point traps respected (§8).
- The e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`,
  `chat_sessions_cross_user_e2e.rs`, blueprints, voice integration,
  static assets) are the contract and stay green through every refactor.
- Checkpoint/restore stays local git verbs only, never pushed; archive
  ≠ delete; archive keeps the session worktree (W1 delete-only cascade).
- Queue editing never loses a message silently (save = in-place
  replace; send-race = toast).
- The LLM may write a skill only when the user explicitly asks, and
  `save_skill` allows no session-wide or permanent "always allow".
- Autonomy stays inside the HL2 rails: writes never L3, `email_send`
  always-ask, never an automatic push / merge / revert; every
  autonomous action (run, schedule, webhook drain) is auditable and
  revocable by the user.
- With `privacy_mode = "strict"`, no `data_class = "sensitive"` payload
  leaves the instance: local-only provider for such rounds, egress
  allowlist unchanged.
- Headless-ingested memory / project memory stays fenced and passes the
  redaction scan (AGENTS.md §6).

## 7. Open decisions for the operator

1. TS migration timing relative to new panels (X2/X6); Vite+SFC
   revisit trigger (> 40 components / unreadable `h()` templates).
2. PWA (L5) and vendor-out-of-embed need sign-off.
3. `db-sqlite`/`db-postgres` markers — RESOLVED 2026-12-17: keep
    the status quo (operator). The markers cfg-gate the
    `pool.rs`/`lib.rs`/`tests.rs` surface and stay honest empty
    flags; forwarding them to the sqlx driver features would break
    every single-driver build until the 35 per-domain repositories
    are cfg-gated too (ungated `Sqlite`/`Postgres` variant enums +
    driver submodules, ~90 `AnyPool` match sites — verified: 570+
    compile errors on `--no-default-features --features db-sqlite`).
    That is a data-access refactor, not a quick win, and no consumer
    builds a single driver today (`nagent-server` always uses the
    default features). Revisit only if a slim-build requirement
    appears.
4. Trust-zone split: after the run model proves itself (§2.3).
5. Cross-user/shared blueprints and schedules: out of v1 (confirm).
6. `auto_create_draft_pr` — RESOLVED 2026-12-16: the per-task toggle
   is rejected (operator: PR creation is a blueprint output node,
   human-gated; no task flag). The invariant stands: no remote git
   verb exists, the `head` branch is human-pushed.
7. HL4 eval scope: product API only, or also in-repo bench tasks?
8. Reasoning levels: keep the Low/Medium/High presets mapped per
   provider, or expose raw budget/effort values? — RESOLVED
   2026-12-17 (plan `1797532119304`, landed `38b5f59`): levels are
   discovered-first from upstream model cards with the built-in /
   operator families as fallback; the UI exposes presets mapped per
   provider; raw budget/effort values are not exposed (§9.3).
9. Strata: keep the OpenAI-compatible path as the default, and
   document the `/anthropic` endpoint mode as the alternative —
   RESOLVED 2026-12-17: confirmed, both modes documented in
   `docs/llm-configuration.md` (operator runbook + the Strata
   section); the per-provider wire rules make the provider
   declaration explicit (§9.3).
10. Typed ports — RESOLVED 2026-12-16 (landed `204eede` + `9ea4349`;
     canonical record `docs/blueprints.md` « Typed ports »): `{{port}}`
     templates kept in parallel, `x-extract` JSON pointer chosen, pins
     always shown. Optional follow-ups (options, not decisions):
     `llm.prompt` typed output ports; pilots beyond GitHub/Shortcut.
11. X1: cross-session **message** search as follow-up (BM25 over
    `chat_messages`, recommended later-not-v1)? Auto-archive policy
    (out of v1)? Exclude archived sessions from `latest_for_user`
    (recommended yes — verify no scheduler test depends on it)?
12. Kokoro: flip the engine default after the MOS gate passes?
    Supertonic 3 / MOSS-TTS-Nano license acceptability for opt-in use?
13. Stock: Finnhub soft-fallback trigger point (quota, latency, ToS
    change)?
14. STT/TTS extraction: the `voice-embedded` toggle decision (embedded
    mode vs the external authenticated voice service) — schedule the
    toggle or close the question.
15. PM1: separate project-memory opt-in vs reusing the existing
    `memory_enabled` preference + kill-switches (recommended: reuse).
16. Anthropic `signature_delta` re-send: schedule a round or keep
    deferred (display-only)?
17. Shell necessity in the dev harness: file edits are covered by the
    structured `local_fs` tools and git by dedicated verbs, so the only
    hard need for `local_exec` is the machine-checked step (build/test
    via the `issue-to-pr` node and the `verify_command` hook). Keep the
    narrow allowlisted exec (recommended) vs replace it with structured
    per-ecosystem runner tools (`cargo_test`, …) — safer and auditable
    but rigid per project type.
18. `privacy_mode = "strict"` as the deployment default, or opt-in?
    (P1-5 plan recommends `Open` as the v1 default —
    `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md`
    §2.4; still the operator's call.)
19. A "quiet hours" window where only urgent reminders fire (scheduler
    pause)?

## 8. Source plans and crosswalk

This file consolidates (and supersedes) the plans below. The
deduplication ran 2026-12-14 per operator instruction — all actionable
content now lives here only; the deleted plans are recoverable from the
git history:

| Source plan | Contributed here | Disposition (2026-12-14) |
| --- | --- | --- |
| `1795942354379` tts-engine-alternatives | pillar B voice quality (§3.3) | annex — keeps requirements + full candidate table + risks |
| `1796633920624` frontend-vue-typescript | §4.2 | annex — keeps target layout + binary prerequisites + code-volume/testing analysis |
| `1796738091518` blueprints-typed-ports-tool-plugging | §2.5 (removed — landed) | deleted 2026-12-16 — implemented; the annex (measured anchors + test plan + risks) is recoverable from the git history |
| `1797432465368` blueprints-typed-ports-impl | §2.5 / P1-3 (removed — landed) | deleted 2026-12-16 — implemented (phases 1–5: `204eede`, `9ea4349`); recoverable from the git history |
| `1797854640000` crate-seams-rest-llm-toolloopctx-voice-p1-7 | §4.1 (D2), §3.3 (D2) | deleted 2026-12-16 — implemented; the open D2 detail lives in §4.1/§3.3 |
| `1797985400000` reasoning-controls-harness-queue-edit | §2.1 (H6) | deleted 2026-12-16 — implemented; the inventory + comparison table are recoverable from the git history |
| `1797361165554` h2-at-mention-context-injection | — | pruned to the remaining flagged options + deferred decision |
| `1797412478194` privacy-tiers-provider-cascade | §3.5 B6 / P1-5 | dedicated plan — open |
| `1797412900000` nagent-bridge-removal | §4.3 / P2-5 | deleted 2026-12-16 — implemented; the inventory + cluster sequence are recoverable from the git history |
| `1797437121000` factory-board-run-graph | §2.8 (HL11) / P2-8 | dedicated plan — open (proposed 2026-12-16, operator ranking pending) |
| `1797490828000` autonomy-triggers | §2.6 / P1-4 | deleted 2026-12-17 — implemented (webhook→runs drain + `webhook_bindings`, polling monitors, settings-export completeness); recoverable from git history |
| `1797495944528` hl6-spec-first-loop | §2.7 / P1-6 | deleted 2026-12-17 — implemented (spec-first loop with human gates, worktree bootstrap, Plan-mode routing); see `docs/specs.md` |
| `1797532119304` per-provider-wire-rules-mistral | §1 backend layer (per-provider wire modules, discovered capabilities registry, model picker reasoning submenus) | landed 2026-12-17 (`38b5f59` + `06fc54c`); file kept as the phase record; resolves §7-8, informs §7-9 |
| (new) project-memory analysis 2026-12-14 | §2.2 (PM1/PM2) | — (born in this consolidation) |

**H-numbering crosswalk** (the collision between the two older plans):

| Old ID (roadmap §5) | New ID | Old ID (plan `1797985400000`) | New ID |
| --- | --- | --- | --- |
| H5 intake→draft-PR | **HL1** | H1 proactive condensing | H1 |
| H7 headless rails | **HL2** | H3 checkpoints | H3 |
| H8 run observability | **HL3** | H4 Plan/Apply | H4 |
| H9 eval suite | **HL4** | H5 rules injection | H5 |
| H10 checkpoint UI | **HL5** | H6 browser/subtasks | H6 (flagged) |

Refer to harness **product-loop** items as HL1–HL5 and context-feature
items as H1–H7 to keep the two families unambiguous.

## 9. Review 2026-12-17 — all-plans pass + persona re-weighting

### 9.1 Per-plan review (all seven `.kilo/plans` files re-read against the code)

| Plan | Status verified against the code | Finding / action |
| --- | --- | --- |
| `1797281405596` consolidated global (this file) | living record | crosswalk missed `1797532119304`; §7-8/§7-9 now resolved; backlog re-weighted (§9.2) |
| `1797532119304` per-provider wire rules | **landed** 2026-12-17 (`38b5f59` + `06fc54c`): per-provider wire modules, discovered capabilities registry (in-memory TTL), typed 3051 error, model picker reasoning submenus | added to §8; resolves §7-8, informs §7-9 |
| `1797412478194` privacy tiers + provider cascade | open; greenfield verified (no `data_class` / `privacy_mode` anywhere in `crates/`) | P1-5; reframed in §9.2 (cascade/failover first) |
| `1797437121000` factory board (HL11) | open, not implemented | §9.2: defer-or-slim recommendation for a solo operator |
| `1795942354379` TTS engine alternatives | annex, consistent with §3.3 | no action |
| `1796633920624` frontend Vue/TS | annex, consistent with §4.2 | §9.2: narrow to phase 0 + phase 3 |
| `1797361165554` H2 at-mention | pruned record, consistent with §2.1 | no action |

Also verified still open: **P1-7** tool-arg validation (`parameters_schema`
is only surfaced to tool search today, never enforced before dispatch);
**HL2 scoped grants** exist as DB types + blueprint routes but no product
surface creates them yet (status line in §2.3 stays accurate).

### 9.2 Persona re-weighting (operator directive 2026-12-17)

Context: nagent is operated as an **autonomous dev harness guided daily
by a senior software engineer + SRE assistant**. What that persona
values: machine-checked quality gates, blast-radius control on every
autonomous dispatch, observability/auditability of every autonomous
action, provider health/failover. What it values less: consumer-assistant
breadth (maps, Home Assistant, translate), voice-command grammar,
multi-operator orchestration consoles.

Revised operative order (IDs stable — the §5 table keeps the
2026-12-14 ranking for the record; this list is the working order):

1. **P1-7 — server-side tool-arg validation** against
   `parameters_schema` before dispatch. Anti-hallucinated args is
   blast-radius control on every autonomous run; verified still open.
2. **P2-6 — HL7 self-review before draft PR + HL8 post-merge
   watcher.** The daily senior-reviewer workflow, machine-checked
   (doc-sync, tests, lint via `verify_command`); never auto-revert.
3. **X12 — unified audit center** (split out of P2-10). "Why did the
   agent do that" over runs, approvals, `auth_events`,
   `webhook_events`; read-only observability (AGENTS.md §9). Pure SRE
   value.
4. **P1-5 — privacy tiers, reframed.** For a single-operator instance
   the strict default matters less than the plan assumed; the
   SRE-valued part is the **provider cascade (health checks +
   failover)**. Recommendation: split the dedicated plan — cascade /
   failover first, `data_class` tagging + `privacy_mode` after;
   default stays `Open` (§7-18 unchanged, operator ratifies).
5. **P2-1 — chat UX depth, bundle split.** Promote **X9**
   (per-session model/temp override + latency/token meter — dev-harness
   observability) and **X2** (read-only agent catalog, cheap); demote
   A3 presets / A6 pins / C2 voice grammar / C4 push-to-talk to
   opportunistic.
6. **P2-3 — PM2 digests + memory browser.** Cross-session handoff for
   long-running harness work; keep mid.
7. **P2-4 — frontend TS, narrowed.** Recommendation: **phase 0 (CI
   gate) + phase 3 (wire-contract `types.ts`) only**. Typed contracts
   are what keep the daily AI assistant from re-introducing UI
   divergences (cf. the chat/blueprint model-selector drift fixed
   2026-12-17); mass conversion of the 89 legacy JS files stays
   not-worth-it (§5.1 chiffrage unchanged).
8. **P2-2 — Kokoro TTS.** Keep; benchmark gate + supply-chain pinning
   unchanged. Mid rank: daily voice user, but a quality jump is not a
   reliability item.
9. **P2-8 — HL11 factory board: defer or slim.** For a solo operator
   the landed HL5 run view + gates already cover the daily loop; the
   graph/kanban/zoom console is multi-operator orchestration UI. If
   picked up, slim to derived-status cards over the existing run list
   first (lanes/DAG/zoom later, if ever).
10. **P2-5 descriptor stage 2, P2-9 (X11 + PM3 fragment), P2-10
    remainder (HL9 parallel attempts, HL10 ecosystem runbooks)** —
    unchanged, mid.
11. **P3-\* — unchanged except P3-3 breadth**: recommend dropping
    maps / Home Assistant / translate from the roadmap (no dev-harness
    value for this persona); keep vision-first (screenshot/diagram
    understanding is dev-relevant) and X6 documents; N8 mobile / PWA
    stay sign-off-gated (§7-2).

### 9.3 Decisions resolved by this pass

- **§7-8 reasoning levels — RESOLVED.** Levels are discovered-first
  from upstream model cards with built-in/operator families as
  fallback (plan `1797532119304`); the UI exposes presets mapped per
  provider; raw budget/effort values are not exposed.
- **§7-9 Strata — RESOLVED.** The OpenAI-compatible path is the
  default; the `/anthropic` endpoint mode is the documented alternative
  (`docs/llm-configuration.md`); provider declaration is explicit
  since the per-provider wire modules landed.