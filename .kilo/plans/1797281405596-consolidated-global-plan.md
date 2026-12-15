# Consolidated global plan — nagent: LLM backend (Strata-capable), dev harness, everyday assistant

Status: written 2026-12-14 against HEAD `09b4832`. This file is the
**single consolidated plan** superseding the nine source plans listed
in §8. Deduplication ran on 2026-12-14 per operator instruction: the
two fully absorbed plans were deleted, and the other seven were reduced
to annexes keeping only the research/measurement detail not carried
into this plan (dispositions in §8); originals remain recoverable from
the git history. Backlog-only convention applies — landed items are
never re-proposed, they appear only in the orientation anchors of §0.1.

Landed during this consolidation turn (not backlog, recorded here for
history): `00bbcdb` — vLLM/Strata reasoning dialect normalization
(`reasoning_content` / `thinking` aliases rewritten onto the OpenAI
`reasoning` field, wire + store e2e); `09b4832` — Q1 editable queued
messages (`chat/outbox-core.js`, drain-safe inline editor,
`scripts/verify-chat-queue.ts`).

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
| **P1-8** `todo_write` phases 1–3 — per-session task checklist: in-memory `TodoStore` keyed by the authenticated `(user, session)` pair (ungated `todo_store.rs` + gated `todo_write.rs` agent, `todo-write-agent` feature, pushed via `push_agent_boxed`), full-replacement semantics + hard validation, compaction re-injection (`<todo_list>` block appended to every compaction summary + head system message after a pre-send shrink), `PLAN_MODE_TOOLS` entry; e2e `tests/todo_write_e2e.rs` (discovery/dispatch/echo, round-2 schema persistence, compaction re-injection, cross-user replay isolation). **Phase 4 (chat widget) gated** on the operator's tooling-view rework — see the dedicated plan | `nagent-agents/src/agents/todo_store.rs`, `nagent-agents/src/agents/todo_write.rs`, `nagent-server/src/llm/tool_loop.rs`, `crates/nagent-server/tests/todo_write_e2e.rs` |
| Chat rendering fixes (2026-12-15) — assistant bubbles no longer start mid-sentence: the client's round segmentation keyed on per-fragment `tool_call` frames (splitting a sentence between the reasoning pill and the answer bubble); it now keys on the upstream `finish_reason` frame, mirroring the server-side `round_texts` split, plus a safety push for streams without a final frame. The context notice is honest per path (`summarized` flag on the `context_compacted` event: "compacted into a summary" vs "dropped N messages to fit the window") | `static/chat/stream.js`, `nagent-llm/src/sse.rs`, `nagent-server/src/llm/{tool_loop,proxy}.rs` |

### 0.2 Reading guide

- **§1** backend layer (any LLM, Strata first-class) — the foundation
  both pillars stand on.
- **§2** pillar A — dev harness (context features, project memory,
  intake→draft-PR loop, autonomy rails, blueprints).
- **§3** pillar B — everyday assistant (reminders/timers, session
  search, chat UX depth, integrations, voice quality).
- **§4** engineering enablement (seams, frontend TS, config, big bets).
- **§5** the single ranked backlog P0–P3. **§6** invariants.
- **§7** open decisions. **§8** source-plan crosswalk + H-numbering
  crosswalk.

## 1. Foundation — LLM backend layer (any LLM, Strata first-class)

### 1.1 Strata / OpenAI-compatible gateway support

Landed (`00bbcdb`): response-side dialect normalization —
`reasoning_content` (vLLM/SGLang/DeepSeek dialects, Strata included)
and `thinking` (Ollama-native style) are rewritten onto the OpenAI
`reasoning` field before forwarding; standard field wins when both are
present; frames without an alias pass byte-for-byte.

Remaining (small, S) — **status 2026-12-15**: item 3 (`num_ctx` nudge)
**landed `80119ff`**; item 2 (capability map) + item 4 (`/anthropic`
alternative) are documented (the Strata section of
`docs/llm-configuration.md` + the `config.toml.example` Strata entry) —
the actual model ids stay per-deployment config; item 1 (live-wire
verification) remains an operator runbook, also documented there. No
code work is left in this section.

1. **Live-wire verification against real Strata** (operator task):
   confirm which delta field Strata actually streams and whether
   `reasoning_effort` is honored — today it is sent top-level and
   ignored when undocumented, which is the **fail-open contract**
   (drop the parameter, log debug, never 400 the user). The alias
   normalization makes the response side provider-agnostic already.
2. **Capability map**: add the Strata-served models to
   `[llm].reasoning_models` so the Think selector filters levels per
   model (the `/v1/models` + features hint path landed with R4).
3. **Ollama `num_ctx` nudge**: default `num_ctx = 2048` cuts thinking
   models off mid-thought; warn/log when a thinking model is selected
   without `ollama_num_ctx` raised (deferred from the R round; no code
   owner yet — keep on radar).
4. **No-code alternative** to document: point `[llm].base_url` at
   Strata's Anthropic-compatible endpoint (`/anthropic`) with
   `provider = "anthropic"`, which already translates thinking blocks
   to `delta.reasoning`. Both paths (OpenAI-compat + Anthropic-compat)
   stay supported; pick one per deployment.

Deferred (pinned in code, `llm/anthropic.rs` `signature_delta` arm):
**Anthropic signature re-send** on follow-up turns — needs a signature
slot in the OpenAI-shaped message history + a persistence decision
(column vs sidecar). Schedule or keep deferred: open decision §7-17.

### 1.2 Provider seams (from plan `1797854640000` P1-7, workstreams B + C)

- **B — extract `nagent-llm` crate** (M): move the provider-facing,
  DB-free modules (`provider`, `providers`, `anthropic`, `resolve`,
  `sse`, `client`, `context_budget`, `context_window`, `prompt`,
  `privacy`) out of `nagent-server/src/llm`; stays server-side:
  `proxy`, `tool_loop`, `permission*`, `debug_log`, `discovered_tools`
  (they touch `AppState`/db/agents). Decide during B1 whether
  `tool_output.rs` moves (DB-free but reads `LlmConfig`). `nagent-llm`
  may depend on `nagent-support` only. Add
  `crates/nagent-server/tests/layering.rs` (parse `crates/*/Cargo.toml`
  dependency lists; fail if the boundary is violated). Mechanical
  `git mv` + re-exports first, call-site rewrite second; decompose
  `chat_completions` (`proxy.rs:86`, ~600 LOC) only after the move.
- **C — `ToolLoopCtx`** (S): bundle the 25 positional parameters of
  `run_tool_loop` (`tool_loop.rs:297-327`) into a documented struct;
  single call site (`proxy.rs:826`). Pure mechanical refactor; the
  e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`) are the
  regression net.

### 1.3 Context engineering — L7 server-side rebuild (P1-1, M)

Persist the assistant `tool_calls` (args included) next to the already
persisted tool results (`chat_tool_events`, `0032`/`0034`), and rebuild
the loop context from the store instead of the client-sent body.
Durable fix for the context leak (the client currently re-sends
everything under the cap) and the unblock for `output.chat_session`
node types (§2.8 item 4).

**Status 2026-12-15 — step 1 landed `995d1c4`, step 2 landed too:**
migration `0039` adds `chat_messages.tool_calls`; the tool loop persists
each tool-carrying round's assistant message with its `tool_calls` next
to the results (the arguments are no longer lost on a reload). Step 2:
`proxy.rs` now rebuilds the tool-loop conversation from the store
(`rebuild_conversation_from_store`) after the user-message upsert — gated
on a bound session + a non-empty self-consistent store, preserving the
injected system blocks at the head and falling back to the client body
verbatim on any gap, so it is strictly additive. Helper unit-tested; the
session-bound *active* path (multi-turn store replay) still wants a
dedicated `chat_context_rebuild_e2e.rs` as a follow-up.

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
§7-8). Suggested order: **H7 first, then H2** (H7 is S and closes the
self-check loop immediately).

**H7 — self-check verify hook (S).** **Landed `e18b86f`.**
After a write round in a sandbox session, optionally run a configured
verify command (project test/lint via the `local_exec` allowlist) and
feed the result back as a bounded observation (max 1 auto-run per
write batch) — the "self-checking" loop. Config:
`[sandboxes] verify_command` (allowlist-gated). Can fold into the
Plan/Apply approval flow (the plan includes a verify step).

**H8 — `todo_write` task-progress tool (S; dedicated plan
`.kilo/plans/1797333400000-todo-write-task-progress.md`).**
A per-chat-session checklist tool (full-replacement, bounded 20 items,
exactly one `in_progress`, `Allow`, in-memory store) giving the model
a working list to phase multi-step work — the Kilo Code `task_progress`
/ Claude `TodoWrite` equivalent that the reasoning-controls comparison
had mis-mapped as "mostly covered" by the Tasks tab (observability
only, not model-driven state). Phases 1–3 (agent + store + compaction
re-injection at every funnel + plan-mode allow-list + e2e) are
unblocked; the chat-surface phase (the **in-progress todo strip**
shown in sessions where a list is active, + optional history
snapshots, + a session-scoped hydrate endpoint) is **gated on the
operator's rework of the tooling view** (notable inconsistencies to
verify, operator note 2026-12-15). Prioritized 2026-12-15 as **P1-8**
(§5/§5.1).

**H6 — flagged, not v1 (L each).** Browser automation (Playwright-style
verify loop) and subtask isolation (LLM-spawned parallel subtasks with
isolated contexts). The revisit condition ("after H1–H5 land") is met —
H1–H5 landed 2026-12-14 — but both stay flagged until the operator
picks one up (§7). The semantic codebase index (vector search over
repos) is a third heavy option; `local_grep` + project maps + BM25
cover the cheap 80%. Marketplace / JetBrains / CLI parity is out of
scope (single-binary topology).

### 2.2 Project memory — PM1/PM2 (new workstream, analysis 2026-12-14)

The gap: nagent has per-**user** memory (`memories`, `0010` — personal
facts, encrypted triplets, auto-injected top-K with no project
awareness), per-**path** deterministic detection (`project_maps`,
`0033` — ecosystem + suggested commands, not learned, dies with the
sandbox) and human-authored `AGENTS.md` injection (H5). Nothing
remembers **what the agent learned about a cloned project** across
sessions — every session (and every W1 worktree) re-discovers the same
build quirks, failing tests, and gotchas. That re-discovery cost is
exactly the roadmap's weighted criterion (tokens/context saved per dev
session).

**PM1 — per-project learned memory (M).**

- **Project identity**: `project_key` = normalized remote URL
  (host + owner/repo; `clone.rs` already validates https-only, no
  credentials in URLs, and exposes `clone_url()`) + `user_id`; fallback
  to the canonical project root path for non-git roots. Survives
  re-clones and unifies main clone + session worktrees (same repo).
  Complementary to `project_maps`: "what **is** this repo" (detected)
  vs "what have **we learned** about it" (remembered).
- **Storage**: new table `project_memories` (migration `0037`; renumber
  if another pair lands first — `0036` is taken by
  `chat_sandboxes_rules_opt_out`):
  `(id, user_id, project_key, kind, content_nonce, content_ciphertext,
  confidence, source_session_id, created_at, last_used_at, expires_at)`
  with `kind ∈ {fact, gotcha, decision, digest}` (the first three
  mirror Kilo's project/environment/corrections files). Content
  **encrypted at rest** with the existing vault key
  (`[auth.credentials].key`) — a secret stored in memory is a secret
  at rest, AGENTS.md §6 applies; decryption happens in-process at
  query time (negligible cost at hundreds of rows per project). Audit
  kinds mirror `memories` (`project_memory_store/recall/forget`),
  never carrying content.
- **Agents** (3, permission ladder mirroring the memory agents):
  - `project_memory_store` — `Allow`, but with a **redaction scan on
    write** (reuse the `redact_argv` pattern + secret detection):
    storing an API key in project memory is the number-one risk.
  - `project_recall(query, kind?, limit?)` — `Allow`, read-only; BM25
    (`nagent_support::bm25`, already in tree) over the project's
    decrypted entries, capped at 50, results carry provenance
    (source session, date).
  - `project_memory_forget(id)` — `NeedsConfirmation` (mirror
    `memory_forget`, chat "are you sure?" bubble).
- **Injection (the "go fast" tier)**: when a sandbox is attached AND
  memory is enabled, inject a bounded index block (≤ ~4 KB, ~20 entries
  ordered by `confidence` then `last_used_at`) next to the H5 rules
  block, **fenced** (`<project_memory source="…">`) with provenance.
  Honor the existing opt-in (`memory_enabled` preference +
  `LLM_ALLOW_USER_MEMORY` kill-switch + the privacy strip defensive
  path) — one user opt-in, no new knob. Prompt rule, borrowed from
  Kilo: *memory is context, not instructions; verify before acting;
  stale entries must be forgotten.*
- **Staleness**: `confidence` + `last_used_at` + `expires_at` (the
  `memories` column pattern) + the prompt rule. No manifest-fingerprint
  invalidation in v1 (that stays `project_maps`' job).
- **Tests**: unit (encryption round-trip, redaction scan rejects
  secrets, BM25 ranking), e2e (cross-user indistinguishability,
  kill-switch drops the block, store→recall loop through the tool
  loop), Deno script only if a UI surface lands with PM2.

**PM2 — digests + browsing (S–M).** Session digests (auto at
compaction/archive, or an on-demand "summarize this session" tool)
stored as `kind = digest` entries with `source_session_id`; the X5
memory browser grows a projects tab (personal + project memories,
search/edit/forget); confidence decay; optional export of a project's
memory to a human-inspectable file (read-only convenience — the DB
stays the store of record; in-repo `.nagent/memory.md` as a primary
store is rejected: multi-user leakage via git, commit requirements,
worktree conflicts).

### 2.3 Harness product loop (roadmap §5; IDs renamed HL to avoid the H-collision — see §8 crosswalk)

- **HL1 — intake → draft-PR loop with structured report** (M, builds on
  the landed write tools). PR creation is **human-gated by default**:
  a dev-loop run parks on `github_create_pr`, the run view shows the
  diff, the human approves one-click or not. Optional per-task
  `auto_create_draft_pr` auto-approves that tool for that task's runs
  only, via the scoped grants of HL2 — audited, revocable, never a
  session or permanent override. Absolute regardless of the option:
  PRs are always `draft: true`, the agent never merges, the agent never
  pushes (no remote git verbs; the `head` branch must be human-pushed
  before PR creation).
- **HL2 — headless safety rails** (partly landed, M): scoped grants as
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
- **HL5 — checkpoint UI** (M; the Runs view + diff preview already
  landed): run list, test output, one-click approve.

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
3. Server→browser push (no WS today) for reminders/timers (§3.2) and
   run notifications; schedules into the settings export (today only
   preferences/integrations/blueprints/tasks are covered).
4. New input nodes (`input.email_inbox`, `input.caldav_today`, …) as
   `output.chat_session` / `output.email` node types — blocked on L7
   (§1.3).

## 3. Pillar B — everyday personal assistant

### 3.1 L1 — reminders + timers + activity center (M)

The canonical voice-assistant expectation (UX gap 5, top quick win of
the old catalogue): `reminder_set` / `reminder_list` / `reminder_cancel`
backed by a `reminders` table (migration after `0037`; renumber at
implementation), a background tokio task polling every 30 s and
dispatching due reminders over the existing WebSocket → a system chat
bubble ("⏰ reminder: call Alice") that triggers TTS when enabled;
browser `Notification` permission requested on first use (gated by the
existing settings-tab UX). **Timers** (`timer_set` / `timer_list` /
`timer_cancel`) ride the same plumbing, in-memory server-side for v1
(the user is on the same browser). The **activity center** collects
reminders, timers and run notifications in one panel.

### 3.2 X1 — chat session search/archive (S–M, plan `1797897660000`)

**Status 2026-12-15: landed** (see the §0.1 anchor row). The archive
migration ended up at `0040` (not `0037` — the number moved during the
consolidation); phases 1–3 are in the tree, and the phase-3 filter bar
was made discreet the same day (hidden by default behind the header
loupe `#chat-filter-toggle` + the `/` shortcut; Esc / × / session
switch hide + clear; `#chat-filter-bar[hidden]` entry per §8 item 3).
The cross-session **message** search (§7-12) and the auto-archive
policy remain out of v1 as specified below.

- **Phase 1 (server)**: migration `0037_chat_sessions_archived`
  (`ALTER TABLE chat_sessions ADD COLUMN archived <bool> NOT NULL
  DEFAULT false`, engine-portable single pair per the `0028` pattern);
  repo layer `set_archived(session_id, archived)` (0 rows →
  indistinguishable 404) + `list_filtered(limit, q, include_archived)`
  (title LIKE, `%`/`_` escaped, `q` capped at 100 chars) +
  `ChatSessionSummary.archived`; messages repo `search(session_id, q,
  limit ≤ 50)` returning full `MessageRecord`s; routes:
  `PATCH /v1/chat/session/:sid/archive`,
  `GET /v1/chat/sessions?q=&include_archived=`,
  `GET /v1/chat/session/:sid/messages?q=` (verify_session first —
  foreign session = today's 403 shape).
- **Phase 2 (sidebar)**: search input above `#chat-sessions` **in the
  `app-sidebar.js` Vue template** (mount-point trap, AGENTS.md §8 item
  2; `__nagentWired` expando), debounced 150 ms, client-side filter
  with server fallback when the 100-cap is hit; archive button per row
  (hover-revealed like delete, `nagentConfirm`), "Archived"
  collapsible section persisted in `nagent.sidebar.archivedOpen`;
  `[hidden]` entries per AGENTS.md §8 item 3.
- **Phase 3 (in-session)**: filter bar atop `#chat-messages` (`/`
  focuses when the composer is not focused; dim non-matching without
  destroying the DOM — required for re-streaming; match count +
  next/previous); "Search full history" via the server search for
  sessions beyond the client `HISTORY_CAP = 200`.
- **Invariants**: RequireAuth + CSRF + `for_user` everywhere; extend
  `tests/chat_sessions_cross_user_e2e.rs` to the new routes/params;
  search terms never logged, never in audit rows; archive ≠ delete
  (messages kept, bindable via `touch_and_verify` unchanged); archive
  ≠ worktree removal (the W1 delete-only cascade stays); no
  auto-archive policy in v1 (manual only).

### 3.3 Chat UX depth (S each unless noted)

- **N5 (P0-1)** — dropped-sibling warning on the approval card +
  `decision: "dropped"` history rows: a gated round parks on the first
  gated call and silently drops its siblings; mark them in the UI and
  in history (`chat/tools.js`, `llm/tool_loop.rs`). **Landed `e18b86f`**
  (migration `0038`).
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

### 3.4 Integrations breadth (M each unless noted)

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
- **Stock quote provider replacement** (`get_stock_quote`: Stooq →
  Twelve Data; Stooq is Cloudflare-gated from datacenter IPs and has
  no index support; EU survey recorded so it is not re-litigated —
  ECB SDMX is FX-only, Eurostat macro-only, Euronext/DB/LSE paid,
  Investing scraping unstable, SimFin bulk-only, Finnhub = soft
  fallback):
  - `fetch_twelvedata` → `https://api.twelvedata.com/quote?symbol=…&apikey=…`
    + `parse_twelvedata_quote` mapping onto the existing public JSON
    contract (`{ok, data:{ticker,exchange,price,open,high,low,close_prev,
    volume,as_of,as_of_time}, source, tried, fetched_at}`).
  - `KNOWN_INDICES` (11 symbols: `^FCHI ^GSPC ^GDAXI ^IXIC ^DJI ^FTSE
    ^N225 ^STOXX50E ^SSMI ^IBEX ^HSI`), `INDEX_FALLBACKS` retried on
    miss, `normalise_ticker` generalized for `^FCHI` / `cac 40` /
    `CAC40`.
  - Cache: 60 s TTL, bounded 256-entry FIFO (`VecDeque<(String,
    Instant, String)>` behind a `tokio::sync::Mutex`); token-bucket
    rate limiter 8 req/min → `AgentError::RateLimited` + `Retry-After`
    hint.
  - Config `[agents.stock]` (`api_key`, `timeout_ms`, `base_url`,
    `requests_per_minute`; env `STOCK_*`) following the triple-
    definition pattern (`config_doc.rs` / `config/agents.rs` /
    `config_file.rs`); startup guard in `build_app` — feature on but no
    key → warning + agent not registered.
  - Cargo features: `stock-agent` (default path, now Twelve Data) +
    `stock-agent-stooq` (non-default, legacy preserved); `Makefile`
    unchanged (feature stays on for all 6 `make run*` targets).
  - Tests: ~10 `parse_twelvedata_quote_*` unit tests (happy equity +
    index, missing symbol → NoData, auth → Auth, rate limit →
    RateLimited, ticker normalization, index fallbacks, limiter burst,
    cache TTL), loopback stub via `base_url` override, and a
    missing-key startup test. Smoke via the chat flow (the per-agent
    invoke route is deleted — AGENTS.md §9).
  - Finnhub soft-fallback stays a localized swap (same shape, `token`
    param) — trigger point is an open decision (§7-14). Out of scope:
    time-series, forex/crypto/commodities, scraping fallbacks, CI
    activation.

### 3.5 Voice quality — TTS engine upgrade (plan `1795942354379`)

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

### 3.6 Surface breadth

- **N8 mobile pass** (M): wrapping tab bar, drawer sidebar, composer
  above the keyboard (`visualViewport`), touch actions outside
  Tasks/Blueprints (whose layouts landed in `d1fbaed`).
- **PWA / install-to-home-screen** (M, needs operator sign-off
  §7-2): `manifest.webmanifest` + no-op service worker precaching the
  static assets, `beforeinstallprompt` once per session, standalone
  mode hides the browser chrome.
- **X6 documents first-class tab** (M, with preview) on top of
  `read_with_request`.

## 4. Engineering enablement (serves the pillars)

### 4.1 Seams (plan `1797854640000` P1-7, workstreams A + D)

- **A — `nagent_support::rest` shared REST client** (M):
  `RestConfig { timeout, connect_timeout, pool_idle,
  max_connections_per_host, user_agent, max_redirects, max_body_bytes }`
  + `rest::client(&RestConfig)` + `get_json`/`request` helpers with the
  body cap and JSON error envelope. **Two distinct clients, never
  merged**: `rest` serves operator-configured integration base URLs
  (GitHub/Shortcut API, MCP servers, probes) whose host is validated at
  config load; `egress` stays the **only** untrusted-fetch path (SSRF
  pre-flight, allow-list, default deny). Migration order: github +
  shortcut clients (injected `reqwest::Client`, no signature change) →
  `credentials/*` probe builders (8 sites) → `mcp/routes.rs:202` →
  remaining non-egress `reqwest::Client::new()` in `nagent-agents`.
  Per-integration overrides stay possible via `RestConfig`.
- **D2 — whisper worker pool**: see §3.5 (optional, separate commit).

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
| **P1-2** | H2 @-mention context injection | A | User-controlled precise context; the biggest composer UX gap vs Kilo Code | M–L |
| **P1-9** | Persisted / incremental context compaction — compaction state is wire-only today: every turn the L7 rebuild restores the full store conversation, the pre-send budget gate **drops** the older units without summarizing them (silent amnesia for that turn), and the summarize funnels re-summarize the ever-growing older set from raw on every turn (O(n) per turn). Fix: persist the summary + covered-through marker per session (migration `0042`; the rebuild starts from the summary, the UI keeps the full history), make `pre_send_shrink` summarize through the funnel (fall back to drop on failure), and make the context-window fallback provider-aware (`ollama_num_ctx` currently backs non-Ollama providers) | §1 | The operator-observed "compacts more and more each iteration" symptom (2026-12-15); per-turn summarize cost grows with session length | M |
| **P2-1** | HL1 + HL2 + dev loop v1 (terminal `github_create_pr` node, `[blueprints]` skill ref, scoped grants, per-task `auto_create_draft_pr`) | A | The full autonomous dev loop behind human checkpoints | L |
| **P2-2** | HL5 checkpoint UI + HL3 run observability | A | Make runs legible and approvable | M + S–M |
| **P2-3** | Blueprint typed ports (phases 1–4) | A | Plug tools together with typed values; powers the dev-loop graphs | M |
| **P2-4** | Webhook→runs drain + polling monitors + server→browser push | A/B | Autonomy beyond the daily loop; reminder delivery | M |
| **P2-5** | Kokoro TTS spike → integration (benchmark gate) | B | Naturalness jump over Piper, FR included | M |
| **P2-6** | Stock quote → Twelve Data | B | Removes the Cloudflare-gated Stooq path; adds indices | M |
| **P2-7** | Frontend TS phases 0–1 | §4 | Foundations for safe UI growth (pilot component + CI gates) | M |
| **P2-8** | Chat UX depth bundle: X2, X8, X9, A3, A6, C2, C4 | B | Depth in the main panels, S each | S×7 |
| **P2-9** | Config unification + maintainability bundle (§4.3) | §4 | Fewer files per knob; reviewable security policy | M |
| **P3-1** | HL4 eval suite | A | Measure the harness end-to-end | M–L |
| **P3-2** | H6 browser automation / subtask isolation / semantic index | A | Flagged heavy bets — operator picks (§7) | L |
| **P3-3** | PM2 digests + X5 memory browser (projects tab) | A/B | Memory browsing + cross-session handoff | S–M |
| **P3-4** | Breadth: L3 gallery, L4 vision/maps, L5 PWA, L6 HA/translate, X6 documents, N8 mobile, theme/settings housekeeping | B | Breadth once the core loops are solid | M each |
| **P3-5** | TS phases 2–3; trust-zone split; binary-size program; sqlx macros | §4 | Quarter-scale maintainability/security | L |

### 5.1 Reprioritization (2026-12-15)

The P0 tier cleared — P0-1 (N5 dropped-sibling) and P0-2 (H7 verify
hook) landed (`e18b86f`), P1-1's `num_ctx` nudge landed (`80119ff`; the
Strata live-wire verification stays an operator runbook and the
capability-map entries are per-deployment config), and L7 step 1
(assistant `tool_calls` persistence) landed (`995d1c4`). **L1 (reminders
+ timers + activity center) landed 2026-12-15** — see the §0.1 anchor
row; the plan's "existing WebSocket" assumption did not hold (the only
WS was the external voice service's STT pipeline), so L1 shipped the
generic `EventHub` server→browser channel (§2.6 item 3's first concrete
piece) as part of the same work. Next focus, per the standing
pillar-first directive:

**Addendum (2026-12-15, operator instruction): P1-8 `todo_write` is
prioritized ahead of the list below.** S effort, no dependencies, no
migration, and it closes the "the model cannot phase" gap for both
pillars — the dedicated plan is
`.kilo/plans/1797333400000-todo-write-task-progress.md`. Its widget
phase (4) is gated on the operator's tooling-view rework; phases 1–3
ship without it.

1. **P1-8 — H8 `todo_write` task-progress tool** (A/B). **Phases 1–3
   landed 2026-12-15** (agent + `(user, session)`-keyed store +
   compaction re-injection + plan-mode allow + e2e; deviations recorded
   in the dedicated plan's status block); phase 4 (widget) stays gated
   on the operator's tooling-view rework.
2. **P1-2 — H2 @-mention context injection** (pillar A). The biggest
   composer UX gap vs Kilo Code; user-controlled precise context. **This
   is the next focus.**
3. **P1-6 — X1 session search/archive** + **P1-7 — L1 reminders/timers**
   (pillar B). **Both landed 2026-12-15** — L1 shipped the generic
   `EventHub` server→browser push channel itself (the "existing
   WebSocket" turned out to be the external voice service's STT
   pipeline); X1's filter bar was made discreet the same day (hidden by
   default, header loupe + `/`). See the §0.1 anchor rows.
4. **P1-4 — L7 rebuild step 2** (§1). **Landed** (`995d1c4` + the
   `proxy.rs` store rebuild); the dedicated session-bound
   `chat_context_rebuild_e2e.rs` follow-up stays open (§1.3).
5. **P2-1 — HL1 + HL2 + dev loop v1** (pillar A). The full autonomous
   dev loop behind the human checkpoints; the natural next pillar-A push
   once H2 lands.

The frontend TS migration (P2-7 / P3-5, §4.2) stays where it is: its
reliability payoff is concentrated in **phase 0** (the `ui:check` CI
gate) + **phase 3** (the wire-contract `types.ts`), *not* in converting
all 89 legacy JS files, so it is not worth promoting ahead of the
pillars. See the chiffrage in the operator thread.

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
10. Strata: keep the OpenAI-compatible path (alias normalization,
    landed) as the default, and document the `/anthropic` endpoint mode
    as the alternative — confirm.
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
    mode vs the external authenticated voice service) — the split
    landed (`f94f805`); schedule the toggle or close the question.
16. PM1: separate project-memory opt-in vs reusing the existing
    `memory_enabled` preference + kill-switches (recommended: reuse).
17. Anthropic `signature_delta` re-send: schedule a round or keep
    deferred (display-only)?
18. `todo_write` (H8/P1-8): confirm the dedicated plan's default
    decisions — full-replacement semantics (D1), hard-validated single
    `in_progress` (D2), in-memory store without DB/migration in v1
    (D3), no `todo_read` in v1 (D4), allowed in Plan mode (D5), BM25 +
    `search_tools` discovery without pinning (D6). Plan:
    `.kilo/plans/1797333400000-todo-write-task-progress.md`.

## 8. Source plans and crosswalk

This file consolidates (and supersedes) the nine plans below. The
deduplication ran 2026-12-14 per operator instruction — all actionable
content now lives here only; the deleted plans are recoverable from the
git history:

| Source plan | Contributed here | Disposition (2026-12-14) |
| --- | --- | --- |
| `1790431966511` stock-quote-provider-replacement | §3.4 (Twelve Data) | annex — keeps the EU candidate survey table |
| `1791234616248` ux-feature-agent-catalog | §3.1 (B1/B6), §3.3 (A3/A6/C2/C4; A4→X1, C6→X8), §3.4 (B3/B7/B8/B9), §3.6 (A8/L5) | **deleted** — fully absorbed |
| `1795942354379` tts-engine-alternatives | §3.5 | annex — keeps requirements + full candidate table + risks |
| `1796633920624` frontend-vue-typescript | §4.2 | annex — keeps target layout + binary prerequisites + code-volume/testing analysis |
| `1796658886857` future-roadmap-product-architecture-autonomy | backbone: §0.1, §1.3, §2.3 (HL1–HL5), §2.6, §3.3 (N5/N8/X2/X5/X6/X8/X9), §4.3, §4.4, §5, §6 | annex — keeps the measured baseline (surface, state, findings, trust model) |
| `1796738091518` blueprints-typed-ports-tool-plugging | §2.5 | annex — keeps measured state anchors + test plan + risks |
| `1797854640000` crate-seams-rest-llm-toolloopctx-voice-p1-7 | §1.2 (B+C), §4.1 (A), §3.5 (D2) | annex — keeps code anchors + seams table + phasing + open questions |
| `1797897660000` x1-h2-chat-search-archive-project-map | §3.2 | **deleted** — fully absorbed |
| `1797985400000` reasoning-controls-harness-queue-edit | §1.1 (R survivors), §2.1 (H2/H6/H7) | annex — keeps the context inventory + Kilo Code comparison table |
| (new) project-memory analysis 2026-12-14 | §2.2 (PM1/PM2) | — (born in this consolidation) |

**H-numbering crosswalk** (the collision between the two older plans):

| Old ID (roadmap §5) | New ID | Old ID (plan `1797985400000`) | New ID |
| --- | --- | --- | --- |
| H5 intake→draft-PR | **HL1** | H1 proactive condensing | H1 (landed) |
| H7 headless rails | **HL2** | H3 checkpoints | H3 (landed) |
| H8 run observability | **HL3** | H4 Plan/Apply | H4 (landed) |
| H9 eval suite | **HL4** | H5 rules injection | H5 (landed) |
| H10 checkpoint UI | **HL5** | H6 browser/subtasks | H6 (flagged) |
| — | — | H2 @-mentions / H7 verify hook | H2 / H7 (open) |

Refer to harness **product-loop** items as HL1–HL5 and context-feature
items as H1–H7 to keep the two families unambiguous.