# Consolidated global plan — nagent: LLM backend (Strata-capable), dev harness, everyday assistant

Status: written 2026-12-14 against HEAD `09b4832`. This file is the
**single consolidated plan** superseding the nine source plans listed
in §8. Deduplication ran on 2026-12-14 per operator instruction: the
two fully absorbed plans were deleted, and the other seven were reduced
to annexes keeping only the research/measurement detail not carried
into this plan (dispositions in §8); originals remain recoverable from
the git history. Backlog-only convention applies — landed items are
never re-proposed, they appear only in the orientation anchors of §0.1.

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

### 0.1 Landed anchors (compact — no re-proposal)

| Surface | Where |
| --- | --- |
| Reasoning controls R1–R5 (per-turn `reasoning.level`, Think selector, capability map, persisted trace, pill) | `docs/ui_features.md` §4.6.6, `docs/llm-configuration.md` |
| H1 proactive condensing + pre-send budget gate; `context_compacted` SSE | `llm/context_budget.rs`, `tool_loop.rs` |
| H3 per-turn checkpoints + restore (`nagent-checkpoint:` commits) | `sandboxes/checkpoints.rs` |
| H4 Plan/Apply per-session mode, `PLAN_MODE_TOOLS` read-only set | `llm/tool_loop.rs` |
| H5 AGENTS.md rules auto-injection per attached sandbox (opt-out `0036`) | `sandboxes/rules.rs` |
| W1 chat-session worktrees (`local_git_worktree`, `0035`) | `sandboxes/chat_worktree.rs` |
| Q1 editable queued messages | `chat/outbox-core.js`, `chat/queue.js` |
| Strata/vLLM dialect normalization | `llm/sse.rs` (`rewrite_reasoning_aliases`) |
| P0-1 client tool-history cap + `llm_visible_tool_content` summarization | `llm/tool_output.rs` |
| Tool duration + reload restore; narration persisted separately | `7d9d2eb`, `b175124` |
| Voice-service split (external service, JWT, `/v1/audio/speech`) | `crates/nagent-voice-service` (`f94f805`) |
| Scheduler + headless runs (`0023`), webhook receiver, permission ladder L0–L3 + `tool_permissions` + `pending_approvals` | `scheduler/`, `webhooks/`, `llm/permission.rs` |
| GitHub 22 read + 4 write tools (draft-only PR, never push), Shortcut, CalDAV, email, X, MCP, memory (4 agents), local_fs/local_exec (allowlist + `git_write_verbs`), skills | `agents/`, `credentials/`, `mcp/` |
| `project_maps` detection cache (`0033`), diagnostics (H1), BM25 `search_tools` | `sandboxes/project_map.rs`, `nagent-support/src/bm25.rs` |
| Chat sessions server-side + worktrees + fork/export | `chat/sessions.rs`, `chat/` module tree |
| **PM1** per-project learned memory — encrypted `project_memories` (migration `0037`), 3 agents (`project_memory_store`/`project_recall`/`project_memory_forget`), `<project_memory>` auto-inject, redaction scan | `nagent-db/src/project_memories.rs`, `nagent-agents/src/agents/project_memory.rs`, `nagent-server/src/project_memories/` (`a674584`, `5f2ec4a`) |
| **P1-7 seams** — shared `nagent_support::rest` client, `ToolLoopCtx`, `nagent-llm` crate (incremental: `sse` + `context_budget` + layering test) | `nagent-support/src/rest.rs`, `nagent-server/src/llm/tool_loop.rs`, `crates/nagent-llm/`, `nagent-server/tests/layering.rs` (`b3bb486`, `a674584`) |
| **N5 / P0-1** dropped-sibling warning — a gated round's sibling tool_calls get a `chat_tool_events` row with `decision:"dropped"` (migration `0038`) + the approval card lists them | `nagent-server/src/llm/tool_loop.rs`, `static/chat/tools.js`, `static/vue-components.js`, `nagent-db/src/chat_tool_events.rs` (`e18b86f`) |
| **H7 / P0-2** self-check verify hook — `[sandboxes] verify_command` runs once per turn through `local_exec` after a write round, fed back as a bounded observation | `nagent-server/src/config/sandboxes.rs`, `nagent-server/src/llm/tool_loop.rs` (`e18b86f`) |
| **P1-1** Ollama `num_ctx` nudge — a testable predicate + once-per-model warn when a thinking model runs on the 2048 default (Strata live-wire verification stays an operator runbook) | `nagent-server/src/llm/provider.rs` (`80119ff`) |
| **L7** server-side context rebuild — step 1: `chat_messages.tool_calls` (migration `0039`) persisted per tool-carrying round; step 2: `proxy.rs` rebuilds the tool-loop conversation from the store (gated + client-body fallback, system blocks preserved) | `nagent-db/src/chat_messages.rs`, `nagent-server/src/llm/tool_loop.rs`, `nagent-server/src/llm/proxy.rs` (`995d1c4`, rebuild follow-up) |
| **L1** reminders + timers + activity center — `reminders` table (migration `0041`), 6 agents (`reminder_set/list/cancel`, `timer_set/list/cancel`, `reminders-agent` feature, all `Allow`), boot supervisor (atomic claim, `[reminders]` config), `EventHub` server→browser WS (`GET /api/events`, connect-time catch-up), activity drawer + Tasks-tab pane + system bubbles + browser notifications (Settings → Notifications tab) + TTS read-aloud; e2e `tests/reminders_e2e.rs` | `nagent-db/src/reminders.rs`, `nagent-agents/src/agents/reminders.rs`, `nagent-server/src/reminders/`, `static/chat/activity.js`, `static/chat/activity-panel.js`, `static/settings-notifications.js`, `static/tasks-view.js` |
| **X1** session archive + in-conversation filter — `chat_sessions.archived` (migration `0040`) + `set_archived`/`list_filtered`/messages search routes, sidebar archive section, filter bar; the filter is **hidden by default** behind the header loupe (`#chat-filter-toggle`) and the `/` shortcut (2026-12-15 UX pass: Esc/×/session-switch hide + clear); e2e extends `chat_sessions_cross_user_e2e.rs` | `nagent-db/src/chat_sessions.rs`, `nagent-db/src/chat_messages.rs`, `nagent-server/src/chat/sessions.rs`, `nagent-server/src/chat/messages.rs`, `static/chat/filter-bar.js`, `static/app-sidebar.js` |
| **P1-8** `todo_write` phases 1–4 — per-session task checklist landed: in-memory `TodoStore` keyed by `(user, session)`, full-replacement semantics + hard validation, compaction re-injection, `PLAN_MODE_TOOLS` entry, e2e (`36498c2`); chat widget landed as inline cards + header popover with progress badge + `GET /v1/chat/session/:sid/todos` (`775f23f`, `00e71d6` — the strip was dropped in favor of the popover). **Sole outstanding item:** the Deno verify script `scripts/verify-todo-widget.ts` | `nagent-agents/src/agents/todo_{store,write}.rs`, `static/chat/todo-strip.js`, `crates/nagent-server/tests/todo_write_e2e.rs` |
| Chat rendering fixes (2026-12-15) — assistant bubbles no longer start mid-sentence: the client's round segmentation keyed on per-fragment `tool_call` frames (splitting a sentence between the reasoning pill and the answer bubble); it now keys on the upstream `finish_reason` frame, mirroring the server-side `round_texts` split, plus a safety push for streams without a final frame. The context notice is honest per path (`summarized` flag on the `context_compacted` event: "compacted into a summary" vs "dropped N messages to fit the window") | `static/chat/stream.js`, `nagent-llm/src/sse.rs`, `nagent-server/src/llm/{tool_loop,proxy}.rs` |
| **P0-1 persisted / incremental compaction** — compaction summary + covered-through marker persist per session (`chat_compactions`, migration `0042`); the L7 rebuild starts from the summary; `pre_send_shrink` summarizes through the funnel (drop as fallback); context-window fallback provider-aware (`ollama_num_ctx` Ollama-only) | `nagent-server/src/llm/compaction.rs`, `nagent-db/src/chat_compactions.rs`, `nagent-llm/src/context_window.rs` (`7ee0a9f`) |
| **Parallel independent sibling tool calls** (consolidated §1.3 P1-1) — a round's non-gated calls dispatch concurrently (`tokio::spawn`); the permission ladder and the result order stay sequential; a panicking agent degrades to a tool error | `nagent-server/src/llm/tool_loop.rs`, `nagent-server/tests/parallel_tools_e2e.rs` (`7ee0a9f`) |
| **P1-5 `nagent-llm` extract finished** — `config` / `provider` / `anthropic` / `client` / `context_window` / `privacy` / the clean `prompt` half moved out of `nagent-server`; `chat_completions` decomposed into `proxy/` stage modules (`user_blocks`, `sandbox`, `persistence`, `round_zero`, `tools`); `providers` + `resolve` stay server-side (DB/state glue) | `crates/nagent-llm/src/`, `nagent-server/src/llm/proxy/` (`7ee0a9f`) |
| **P2-3 `get_stock_quote` → Twelve Data** — equities + the 11 major indices, operator API key with a boot guard (no key → not registered), 60 s response cache, 8 req/min token bucket, index aliases + fallback spellings; Stooq preserved behind the non-default `stock-agent-stooq` | `nagent-agents/src/agents/stock_agent.rs`, `stock_agent_stooq.rs` (`f103bfc`) |

### 0.2 Reading guide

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

No open code work — the dialect normalization and the `num_ctx` nudge
are in; model ids and the `/anthropic` alternative are per-deployment
config in `docs/llm-configuration.md`; live-wire Strata verification is
an operator runbook. Deferred (pinned in code, `llm/anthropic.rs`
`signature_delta` arm): **Anthropic signature re-send** on follow-up
turns — open decision §7-17.

### 1.3 Context engineering follow-ups

- **`chat_context_rebuild_e2e.rs` (S):** dedicated e2e for the
  session-bound active path (multi-turn store replay).

## 2. Pillar A — dev harness

Goal (unchanged): an AI (nagent's own agents or any external agent via
the API) drives development on the **user's** projects end-to-end:
task in → isolated run → patch + machine-checked results → draft PR →
human review → merge. Repo-internal DX stays out of scope (operator
decision 2026-12-21).

### 2.1 Context features (Kilo-Code-inspired; IDs from plan `1797985400000`)

**H2 — @-mention context injection in the composer (M–L).**
`@file:<path>`, `@folder:<path>`, `@url:<link>`, `@diff` (sandbox git
diff via `sandboxes/diff.rs`), `@doc:<id>` resolved **server-side at
send time**: files/folders read through the attached sandbox (confined
roots, size caps, untrusted-fenced per AGENTS.md §6), URLs through the
egress client (SSRF pre-flight). Injected as a fenced context block,
never raw trust; mention chips render in the composer — `#chat-form`
is a Vue mount point, so the chip UI lives in the
`chat-composer-view.js` template, wired after mount (AGENTS.md §8
item 2). v1 scope: files / folders / url / diff (open decision
§7-8).

**H6 — flagged, not v1 (L each).** Browser automation (Playwright-style
verify loop) and subtask isolation (LLM-spawned parallel subtasks with
isolated contexts) stay flagged until the operator picks one up (§7).
The semantic codebase index (vector search over repos) is a third heavy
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
- Open decisions §7-11 (templates kept? `x-extract` vs `{ports:{}}`
  envelope? `llm.prompt` typed output later? pilot scope? pins always
  shown vs collapsed?).

### 2.6 Autonomy extension (roadmap §3.3)

1. Drain `webhook_events` into runs (event-driven review; the receiver
   only enqueues today).
2. Polling monitors with persisted cursors (nearly free thanks to the
   GitHub L2 ETag cache).
3. Schedules into the settings export (today only
   preferences/integrations/blueprints/tasks are covered).
4. New input nodes (`input.email_inbox`, `input.caldav_today`, …) as
   `output.chat_session` / `output.email` node types.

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

- **L2 — daily proactive brief** (M): a shipped, customizable scheduled
  blueprint aggregating inbox / calendar / GitHub notifications /
  reminders / weather into one chat message + browser notification.
  Builds on the scheduler + §2.6 input nodes + L1. Channel: chat bubble
  (recommended, §7-21).
- **L3 — mail/calendar triage as drafts only** (M):
  `email_draft_reply` returns a draft, never sends (`email_send` stays
  pinned always-ask); `caldav_suggest_slots` proposes, writes only on
  confirm. Proactive without autonomous side effects.
- **X10 — scoped delegation `task_delegate`** (M): the chat spawns one
  subtask with an isolated context, read-only tools, round/time caps,
  and a fenced (untrusted) report. The safe first step of H6 subtask
  isolation; §7-19 decides the delegation ceiling.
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
  The core self-hosted trust differentiator (§7-20 decides the default).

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

Config unification (drop the `config/agents.rs` mirrors, ~2k LOC;
AGENTS.md §5 doc sync over 241 env vars); shared `egress_config_for`
(still defined in 5 agent files); dead-code removal (26 remaining
`#[allow(dead_code)]`); inline tests out of mega-files (`github/mod.rs`,
`permission.rs`, `config_file.rs`); finish the `__nagent*` bridge
removal (51 files); lazy-load heavy vendor; descriptor-driven
confirmation policy (96 `requires_confirmation` + 67 `untrusted_output`
impls vs the descriptor table); resolve the `db-sqlite`/`db-postgres`
markers (§7-3).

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
| **P0-2** | Dev loop v1: HL1 + HL2 scoped grants + terminal `github_create_pr` node + `[blueprints]` skill ref + per-task `auto_create_draft_pr` (§2.3–2.4) | A | The harness working end-to-end in dev, behind human checkpoints | L |
| **P0-3** | H2 @-mention context injection (§2.1) | A | User-controlled precise context; the biggest composer UX gap vs Kilo Code | M–L |
| **P1-2** | Leftover e2e/scripts: `chat_context_rebuild_e2e.rs`, `scripts/verify-todo-widget.ts` | §1/A | Close the open follow-ups | S |
| **P1-3** | HL5 checkpoint UI + HL3 run observability (§2.3) | A | Make runs legible and approvable in dev | M + S–M |
| **P1-4** | Blueprint typed ports, phases 1–4 (§2.5) | A | Plug tools together with typed values; powers the dev-loop graphs | M |
| **P1-6** | Webhook→runs drain + polling monitors + schedules in settings export + new input nodes (§2.6) | A/B | Autonomy beyond the daily loop | M |
| **P1-7** | Privacy tiers: `data_class` per agent + `privacy_mode` + provider cascade respecting tiers (§3.5 B6) | B/§1 | Self-hosted trust: sensitive data never leaves the instance in strict mode; foundation for the P2 autonomy items | M–L |
| **P1-8** | HL6 spec-first loop (§2.7) | A | Structured intake → approved spec → plan → tasks, each gate human | M–L |
| **P1-9** | Server-side tool-arg validation against `parameters_schema` before dispatch (§1.3) | §1 | Anti-hallucinated args; generalizes the MCP `sanitize_args` pattern to every agent | S–M |
| **P2-1** | Chat UX depth bundle: X2, X8, X9, A3, A6, C2, C4 (§3.1) | B | Depth in the main panels, S each | S×7 |
| **P2-2** | Kokoro TTS spike → integration, benchmark gate (§3.3) | B | Naturalness jump over Piper, FR included | M |
| **P2-4** | PM2 digests + X5 memory browser with projects tab (§2.2) | A/B | Memory browsing + cross-session handoff | S–M |
| **P2-5** | Frontend TS phases 0–1 (§4.2) | §4 | Foundations for safe UI growth (pilot component + CI gates) | M |
| **P2-6** | Config unification + maintainability bundle (§4.3) | §4 | Fewer files per knob; reviewable security policy | M |
| **P2-7** | L2 daily proactive brief (§3.5) on top of P1-6 input nodes + scheduler | B | The assistant acts before being asked, safely | M |
| **P2-8** | HL7 self-review before draft PR + HL8 post-merge watcher (§2.7) | A | Machine-checked quality gate + post-merge signal, never auto-revert | M |
| **P2-9** | L3 mail/calendar triage as drafts only — `email_draft_reply`, `caldav_suggest_slots` (§3.5) | B | Proactive triage without autonomous sends | M |
| **P2-10** | X10 scoped delegation `task_delegate` — read-only subtasks, fenced report (§3.5) | A/B | Safe first step of H6 subtask isolation | M |
| **P2-11** | PM3 memory consolidation + X11 user profile (§3.5) | B | Long-horizon memory that stays coherent + personalization | S–M |
| **P2-12** | X12 unified audit center + HL9 parallel attempts + HL10 ecosystem runbooks (§2.7, §3.5) | A/B | Auditability, parallel hypotheses, per-ecosystem defaults | M each |
| **P3-1** | HL4 eval suite through the product API | A | Measure the harness end-to-end | M–L |
| **P3-2** | H6 heavy bets: browser automation / subtask isolation / semantic index | A | Flagged — operator picks (§7) | L |
| **P3-3** | Breadth: HA/translate/maps/vision, X6 documents, N8 mobile, PWA, theme/settings housekeeping (§3.2–3.4) | B | Breadth once the core loops are solid | M each |
| **P3-4** | TS phases 2–3; trust-zone split; binary-size program; sqlx macros (§4) | §4 | Quarter-scale maintainability/security | L |

### 5.1 Focus order

P0 first, in table order: the dev loop only works correctly end-to-end
once P0-2 (intake → draft PR behind human checkpoints) and P0-3
(precise context injection) are in.

The frontend TS migration (P2-5 / P3-4, §4.2) stays where it is: its
reliability payoff is concentrated in **phase 0** (the `ui:check` CI
gate) + **phase 3** (the wire-contract `types.ts`), *not* in converting
all 89 legacy JS files, so it is not worth promoting ahead of the
pillars. See the chiffrage in the operator thread.

P1-7 (privacy tiers) is the trust foundation for the P2 autonomy
items (L2 / L3 / X10): schedule it inside P1, not after.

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
8. H2 @-mention v1 scope: files/folders/url/diff (recommended) vs also
   `@code` (definition lookup)?
9. Reasoning levels: keep the Low/Medium/High presets mapped per
   provider, or expose raw budget/effort values?
10. Strata: keep the OpenAI-compatible path as the default, and
    document the `/anthropic` endpoint mode as the alternative —
    confirm.
11. Typed ports: keep `{{port}}` templates in parallel (recommended)?
    `x-extract` JSON pointer (recommended) vs `{ports: {…}}` envelope?
    `llm.prompt` typed output ports later? Pilot scope GitHub/Shortcut
    only vs also email/caldav? Pins always shown vs collapsed?
12. X1: cross-session **message** search as follow-up (BM25 over
    `chat_messages`, recommended later-not-v1)? Auto-archive policy
    (out of v1)? Exclude archived sessions from `latest_for_user`
    (recommended yes — verify no scheduler test depends on it)?
13. Kokoro: flip the engine default after the MOS gate passes?
    Supertonic 3 / MOSS-TTS-Nano license acceptability for opt-in use?
14. Stock: Finnhub soft-fallback trigger point (quota, latency, ToS
    change)?
15. STT/TTS extraction: the `voice-embedded` toggle decision (embedded
    mode vs the external authenticated voice service) — schedule the
    toggle or close the question.
16. PM1: separate project-memory opt-in vs reusing the existing
    `memory_enabled` preference + kill-switches (recommended: reuse).
17. Anthropic `signature_delta` re-send: schedule a round or keep
    deferred (display-only)?
18. Shell necessity in the dev harness: file edits are covered by the
    structured `local_fs` tools and git by dedicated verbs, so the only
    hard need for `local_exec` is the machine-checked step (build/test
    via the `issue-to-pr` node and the `verify_command` hook). Keep the
    narrow allowlisted exec (recommended) vs replace it with structured
    per-ecosystem runner tools (`cargo_test`, …) — safer and auditable
    but rigid per project type.
19. `task_delegate` ceiling: read-only only (recommended) vs a subset
    of write tools with per-call confirmation?
20. `privacy_mode = "strict"` as the deployment default, or opt-in?
21. Daily brief channel: chat bubble (recommended) vs email?
22. A "quiet hours" window where only urgent reminders fire (scheduler
    pause)?

## 8. Source plans and crosswalk

This file consolidates (and supersedes) the nine plans below. The
deduplication ran 2026-12-14 per operator instruction — all actionable
content now lives here only; the deleted plans are recoverable from the
git history:

| Source plan | Contributed here | Disposition (2026-12-14) |
| --- | --- | --- |
| `1790431966511` stock-quote-provider-replacement | pillar B integrations (§3.2, Twelve Data) | annex — keeps the EU candidate survey table; the replacement landed (P2-3, §0.1 anchor) |
| `1791234616248` ux-feature-agent-catalog | pillar B chat UX depth (§3.1) + integrations + surface breadth | **deleted** — fully absorbed |
| `1795942354379` tts-engine-alternatives | pillar B voice quality (§3.3) | annex — keeps requirements + full candidate table + risks |
| `1796633920624` frontend-vue-typescript | §4.2 | annex — keeps target layout + binary prerequisites + code-volume/testing analysis |
| `1796658886857` future-roadmap-product-architecture-autonomy | backbone: §0.1, §2.3 (HL1–HL5), §2.6, §3.1, §4.3, §4.4, §5, §6 | annex — keeps the measured baseline (surface, state, findings, trust model) |
| `1796738091518` blueprints-typed-ports-tool-plugging | §2.5 | annex — keeps measured state anchors + test plan + risks |
| `1797854640000` crate-seams-rest-llm-toolloopctx-voice-p1-7 | §4.1 (D2), §3.3 (D2); §1.2 (B) landed (P1-5, §0.1 anchor) | annex — keeps code anchors + seams table + phasing + open questions |
| `1797897660000` x1-h2-chat-search-archive-project-map | — | **deleted** — fully absorbed |
| `1797985400000` reasoning-controls-harness-queue-edit | §2.1 (H2/H6) | annex — keeps the context inventory + Kilo Code comparison table |
| (new) project-memory analysis 2026-12-14 | §2.2 (PM1/PM2) | — (born in this consolidation) |

**H-numbering crosswalk** (the collision between the two older plans):

| Old ID (roadmap §5) | New ID | Old ID (plan `1797985400000`) | New ID |
| --- | --- | --- | --- |
| H5 intake→draft-PR | **HL1** | H1 proactive condensing | H1 |
| H7 headless rails | **HL2** | H3 checkpoints | H3 |
| H8 run observability | **HL3** | H4 Plan/Apply | H4 |
| H9 eval suite | **HL4** | H5 rules injection | H5 |
| H10 checkpoint UI | **HL5** | H6 browser/subtasks | H6 (flagged) |
| — | — | H2 @-mentions | H2 (open) |

Refer to harness **product-loop** items as HL1–HL5 and context-feature
items as H1–H7 to keep the two families unambiguous.