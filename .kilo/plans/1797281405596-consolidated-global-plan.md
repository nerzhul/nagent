# Consolidated global plan — nagent: LLM backend (Strata-capable), dev harness, everyday assistant

Status: written 2026-12-14 against HEAD `09b4832`. This file is the
**single consolidated plan** superseding the source plans listed
in §8. Deduplication ran on 2026-12-14 per operator instruction:
fully absorbed plans were deleted, the others reduced to annexes
(dispositions in §8); originals remain recoverable from the git
history. Backlog-only convention applies — landed items are deleted
from the plans entirely.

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

### 1.3 Context engineering follow-ups

(Landed 2026-12-16: `chat_context_rebuild_e2e.rs` — the dedicated
multi-turn store-replay e2e, `tests/chat_context_rebuild_e2e.rs`;
`scripts/verify-todo-widget.ts` likewise landed.)

## 2. Pillar A — dev harness

Goal (unchanged): an AI (nagent's own agents or any external agent via
the API) drives development on the **user's** projects end-to-end:
task in → isolated run → patch + machine-checked results → draft PR →
human review → merge. Repo-internal DX stays out of scope (operator
decision 2026-12-21).

### 2.1 Context features (Kilo-Code-inspired; IDs from plan `1797985400000`)

**H6 — subtask isolation picked up 2026-12-16: landed as
`task_spawn`** (scoped v1 — nested read-only loop, isolated context,
structural depth cap 1, always per-call approval, fenced report;
plan `1797361165554` §1.1 is the record). Browser automation
(Playwright-style verify loop) stays flagged until the operator picks
it up (§7). The semantic codebase index (vector search over repos) is
the third heavy option; `local_grep` + project maps + BM25 cover the
cheap 80%. Marketplace / JetBrains / CLI parity is out of scope
(single-binary topology).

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

- **HL1 — intake → draft-PR loop with structured report** (M). PR
  creation is **human-gated by default**:
  a dev-loop run parks on `github_create_pr`, the run view shows the
  diff, the human approves one-click or not. Optional per-task
  `auto_create_draft_pr` auto-approves that tool for that task's runs
  only, via the scoped grants of HL2 — audited, revocable, never a
  session or permanent override. Absolute regardless of the option:
  PRs are always `draft: true`, the agent never merges, the agent never
  pushes (no remote git verbs; the `head` branch must be human-pushed
  before PR creation).
- **HL2 — headless safety rails** (M): scoped grants as
  per-`(user, task, tool, arg-pattern)` rows on `tool_permissions`;
  writes never L3; `email_send` always-ask; `push` never; per-run wall
  clock, per-user run slots, min schedule interval, egress allowlists,
  sandbox roots, output caps, secret-free audit rows. First concrete
  use of a scoped grant: the per-task `auto_create_draft_pr` of HL1.
  Risks mitigated (unchanged): prompt injection at scale (fence all
  headless inputs; never let injected text reach an unattended
  approval), headless approval bypass (scoped grants, honor opt-outs),
  webhook abuse (HMAC + caps + limiter), resource exhaustion (slots,
  intervals, caps), L3 egress via `web_fetch` (host allowlist, default
  deny), secrets in child env (reuse the `local_exec` scrub),
  cross-user (everything via `for_user`).
- **HL3 — run observability** (S–M): run ids in logs, `/metrics`,
  debug log, CI link per run.
- **HL4 — eval suite through the product API** (M–L):
  `harness/bench/*.json` fixtures + metrics; fixtures carry no real
  data. Scope (product API only vs in-repo bench tasks): §7-7.
- **HL5 — checkpoint UI** (M): run list, test output, one-click
  approve, diff preview in the run view.

### 2.4 Dev loop v1 (roadmap P1-7, L)

Graph-ify `issue-to-pr`: add a terminal `tool.github_create_pr` node
(it still ends at `output.text` today) and a `[blueprints]`-level
skill reference so a runbook can be attached to a graph. This is the
full autonomous dev loop behind the human checkpoints of HL1/HL5.

### 2.5 Blueprint typed ports (plan `1796738091518`, phases 1–5, M)

Let users plug tools together with **typed** values: a tool that finds
a PR number exposes it as an output port; drag an edge onto the
`number` input port of `tool.github_get_pr` and the call receives a
real JSON integer, not the string `"42"` (today's template
substitution fails or silently stringifies — the pain point).

- **Model** (`nagent-blueprints`): `PortType = Text | Number | Bool |
  Json`; `PortSpec { name, ty }`; `NodeDescriptor` gains optional
  `input_port_types` + `output_ports` (absent = today's single `out:
  Text`); `PortValue` gains `value: serde_json::Value` next to `text`.
  Graph `version` stays 1; old graphs validate and run unchanged.
- **Input ports** of `tool.<agent>` derived from `parameters_schema`
  in `ServerRuntime::extra_node_descriptors` (legacy `input` port
  stays for templates).
- **Output ports** from a new `Agent::output_schema() ->
  Option<Value>` (default `None` = unchanged); extraction pointer via
  `x-extract` JSON pointer into the agent's `{ok, data}` envelope
  (e.g. `github_list_prs`: `number` ← `/data/prs/0/number`); parse
  failure falls back to `out` text + recorded warning.
- **Validation**: source/target ports must exist; exact match OK,
  scalar→Text OK, any→Json OK, Text→Number|Bool **rejected at save
  (400)**; one edge per input port unchanged. Engine: edges into
  arg-named ports set `args[port] = value` (typed) after `render_args`;
  unwired args keep template behavior; `llm.prompt` stays text
  substitution with untrusted fencing unchanged.
- **UI**: one pin per declared port (inputs left, outputs right), label
  + type chip, color per type; drag only to compatible pins (error
  toast otherwise); inspector hides/locks edge-wired args and shows the
  source node; run view shows the typed value that flowed on each edge.
- **Phases**: 1 model + validation + typed application (M) → 2 runtime
  ports + `output_schema` hook + extraction (S–M) → 3 pilot agents
  (`github_list_prs` → `number`, `shortcut_search_stories` → `id`,
  `github_list_issues` → `number`; S) → 4 editor UI (M) → 5 docs
  (`docs/blueprints.md`, `architecture.md`) + e2e (typed edge →
  integer received; mismatch → 400; old graph still runs) (S).
- **Compatibility**: `{{port}}` templates kept alongside (recommended);
  untrusted fencing unchanged; parked approvals unchanged — a typed
  edge never bypasses consent; approval cards keep capped
  `args_summary`, never credentials (§6).
- Open decisions §7-10 (templates kept? `x-extract` vs `{ports:{}}`
  envelope? `llm.prompt` typed output later? pilot scope? pins always
  shown vs collapsed?).

### 2.6 Autonomy extension (roadmap §3.3)

1. Drain `webhook_events` into runs (event-driven review; the receiver
   only enqueues today).
2. Polling monitors with persisted cursors (nearly free thanks to the
   GitHub L2 ETag cache).
3. Schedules into the settings export (today only
   preferences/integrations/blueprints/tasks are covered).

### 2.7 Harness autonomy additions (HL6–HL10) — proposed 2026-12 architecture review

- **HL6 — spec-first loop** (M–L). Intake produces a spec document in
  the attached sandbox (`.nagent/specs/<id>.md`, versioned with the
  repo), then plan → tasks; each transition is a human gate and the
  chat auto-switches to Plan mode (H4) at each step. Depends on HL1 +
  W1 worktrees.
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
- Housekeeping: theme tracked twice (`store.ui.theme` mirroring
  `window.__nagentTheme`) — pick one; settings search; CalDAV/email/X
  dashboards.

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
- **X10 — scoped delegation: landed 2026-12-16 as `task_spawn`** (the
  `task_delegate` name was not kept — the H6 plan file records the
  agent as `task_spawn`): the chat spawns one subtask with an isolated
  context, read-only tools, round/time caps, and a fenced (untrusted)
  report; always per-call approval (§7-18's recommended read-only
  ceiling). Record: `crates/nagent-server/src/agents/task_spawn.rs` +
  `tests/task_spawn_e2e.rs` + plan `1797361165554` §1.1.
- **PM3 — memory consolidation** (M): a scheduled job that
  semantically dedups memories, adjudicates contradictions with the
  LLM, and decays confidence; reflects over PM2 session digests.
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
  The core self-hosted trust differentiator (§7-19 decides the
  default). Detailed implementation plan written 2026-12-16:
  `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md`
  (phases 1–3, fail-closed UX, the three detection points incl. the
  history-replay scan; §7-19 recommendation: default `Open` in v1).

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

### 4.3 Maintainability bundle (medium) — status 2026-12-16

Landed: egress posture locked by per-agent `EgressConfig` tests
(`nagent-agents/src/agents/egress_lock_tests.rs` — the per-agent
`egress_config_for` wrappers stay; their differences ARE the SSRF
posture, and the locks make future dedup passes safe); heavy vendor
lazy-load — ort/vad (~450 KB) moved off the critical rendering path
(loaded on first mic use, `static/audio.js` + `index.html`); inline
tests out of mega-files (done earlier — `permission/tests.rs`
extracted; mega-files ≤ 1 724 LOC).

Deferred to dedicated plans (operator decision 2026-12-16 — L/H-risk,
not one-pass safe): config unification → plan `1797412730173`
(`config/agents.rs` mirrors, ~1 900 LOC, per-integration slices +
env-parity snapshot guard); `__nagent*` bridge removal → plan
`1797412900000` (65 files, ~70 globals, sequenced with the TS
migration).

Remaining quick wins (not yet done): dead-code removal (27
`#[allow(dead_code)]` sites — per-item verification; some are
feature-matrix artifacts); katex/highlight lazy-load (needs the
render-path re-wire — `vue-components.js:108` already degrades
gracefully without `renderMathInElement`); descriptor-driven
confirmation policy (split: `untrusted_output` first, then
`requires_confirmation`; M–L).

Open: `db-sqlite`/`db-postgres` markers (§7-3 — the flags are empty;
sqlx links both drivers unconditionally; delete vs make-real is the
operator's call).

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

| Rank | Item | Pillar | Why now | Effort |
| --- | --- | --- | --- | --- |
| **P0-1** | Dev loop v1: HL1 + HL2 scoped grants + terminal `github_create_pr` node (LANDED 2026-12-16 — the agent already existed; the terminal node was added to `docs/examples/blueprints/issue-to-pr.json`) + `[blueprints]` skill ref + per-task `auto_create_draft_pr` (§2.3–2.4) | A | The harness working end-to-end in dev, behind human checkpoints | L (remaining) |
| **P1-2** | HL5 checkpoint UI + HL3 run observability (§2.3) | A | Make runs legible and approvable in dev | M + S–M |
| **P1-3** | Blueprint typed ports, phases 1–4 (§2.5) | A | Plug tools together with typed values; powers the dev-loop graphs | M |
| **P1-4** | Webhook→runs drain + polling monitors + schedules in settings export (§2.6) | A/B | Autonomy beyond the daily loop | M |
| **P1-5** | Privacy tiers: `data_class` per agent + `privacy_mode` + provider cascade respecting tiers (§3.5 B6) — detailed plan: `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md` (2026-12-16) | B/§1 | Self-hosted trust: sensitive data never leaves the instance in strict mode; foundation for the P2 autonomy items | M–L |
| **P1-6** | HL6 spec-first loop (§2.7) | A | Structured intake → approved spec → plan → tasks, each gate human | M–L |
| **P1-7** | Server-side tool-arg validation against `parameters_schema` before dispatch (§1.3) | §1 | Anti-hallucinated args; generalizes the MCP `sanitize_args` pattern to every agent | S–M |
| **P2-1** | Chat UX depth bundle: X2, X8, X9, A3, A6, C2, C4 (§3.1) | B | Depth in the main panels, S each | S×7 |
| **P2-2** | Kokoro TTS spike → integration, benchmark gate (§3.3) | B | Naturalness jump over Piper, FR included | M |
| **P2-3** | PM2 digests + X5 memory browser with projects tab (§2.2) | A/B | Memory browsing + cross-session handoff | S–M |
| **P2-4** | Frontend TS phases 0–1 (§4.2) | §4 | Foundations for safe UI growth (pilot component + CI gates) | M |
| **P2-5** | Maintainability bundle — partial 2026-12-16 (egress locks + vendor lazy-load landed); config unification → plan `1797412730173`, bridge removal → plan `1797412900000`; dead-code / katex-lazy / descriptor-policy / db-markers remain (§4.3) | §4 | Fewer files per knob; reviewable security policy | M (remaining → L) |
| **P2-6** | HL7 self-review before draft PR + HL8 post-merge watcher (§2.7) | A | Machine-checked quality gate + post-merge signal, never auto-revert | M |
| **P2-7** | L3 mail/calendar triage as drafts only — `email_draft_reply`, `caldav_suggest_slots` (§3.5) | B | Proactive triage without autonomous sends | M |
| **P2-8** | ~~X10 scoped delegation~~ LANDED 2026-12-16 as `task_spawn` (§3.5, plan `1797361165554` §1.1) | A/B | Safe first step of H6 subtask isolation | — |
| **P2-9** | PM3 memory consolidation + X11 user profile (§3.5) | B | Long-horizon memory that stays coherent + personalization | S–M |
| **P2-10** | X12 unified audit center + HL9 parallel attempts + HL10 ecosystem runbooks (§2.7, §3.5) | A/B | Auditability, parallel hypotheses, per-ecosystem defaults | M each |
| **P3-1** | HL4 eval suite through the product API | A | Measure the harness end-to-end | M–L |
| **P3-2** | H6 heavy bets: browser automation / semantic index (subtask isolation landed as `task_spawn`, scoped v1 — §2.1) | A | Flagged — operator picks (§7) | L |
| **P3-3** | Breadth: HA/translate/maps/vision, X6 documents, N8 mobile, PWA, theme/settings housekeeping (§3.2–3.4) | B | Breadth once the core loops are solid | M each |
| **P3-4** | TS phases 2–3; trust-zone split; binary-size program; sqlx macros (§4) | §4 | Quarter-scale maintainability/security | L |

### 5.1 Focus order

P0 first, in table order: the dev loop only works correctly end-to-end
once P0-1 (intake → draft PR behind human checkpoints) is in.

The frontend TS migration (P2-4 / P3-4, §4.2) stays where it is: its
reliability payoff is concentrated in **phase 0** (the `ui:check` CI
gate) + **phase 3** (the wire-contract `types.ts`), *not* in converting
all 89 legacy JS files, so it is not worth promoting ahead of the
pillars. See the chiffrage in the operator thread.

P1-5 (privacy tiers) is the trust foundation for the P2 autonomy
items (L3 / X10): schedule it inside P1, not after.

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
3. `db-sqlite`/`db-postgres` markers: real cfg-gated drivers or delete.
4. Trust-zone split: after the run model proves itself (§2.3/§2.4).
5. Cross-user/shared blueprints and schedules: out of v1 (confirm).
6. `auto_create_draft_pr` never extends to pushing the branch in v1 —
   requires a remote-credential story (askpass guard + scoped token);
   no remote git verb exists today (confirm).
7. HL4 eval scope: product API only, or also in-repo bench tasks?
8. Reasoning levels: keep the Low/Medium/High presets mapped per
   provider, or expose raw budget/effort values?
9. Strata: keep the OpenAI-compatible path as the default, and
   document the `/anthropic` endpoint mode as the alternative —
   confirm.
10. Typed ports: keep `{{port}}` templates in parallel (recommended)?
    `x-extract` JSON pointer (recommended) vs `{ports: {…}}` envelope?
    `llm.prompt` typed output ports later? Pilot scope GitHub/Shortcut
    only vs also email/caldav? Pins always shown vs collapsed?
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
18. `task_delegate` ceiling: read-only only (recommended) vs a subset
    of write tools with per-call confirmation? (RESOLVED 2026-12-16:
    `task_spawn` ships read-only only — the recommended ceiling.)
19. `privacy_mode = "strict"` as the deployment default, or opt-in?
    (P1-5 plan 2026-12-16 recommends `Open` as the v1 default —
    `.kilo/plans/1797412478194-privacy-tiers-provider-cascade.md`
    §2.4; still the operator's call.)
20. A "quiet hours" window where only urgent reminders fire (scheduler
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
| `1796738091518` blueprints-typed-ports-tool-plugging | §2.5 | annex — keeps measured state anchors + test plan + risks |
| `1797854640000` crate-seams-rest-llm-toolloopctx-voice-p1-7 | §4.1 (D2), §3.3 (D2) | annex — keeps the still-open D2 detail |
| `1797985400000` reasoning-controls-harness-queue-edit | §2.1 (H6) | annex — keeps the context inventory + Kilo Code comparison table |
| `1797361165554` h2-at-mention-context-injection | — | pointer index — landed `df392bd` |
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