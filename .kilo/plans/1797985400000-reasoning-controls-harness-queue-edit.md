# Plan — reasoning controls, Kilo-Code-inspired dev harness, editable queue

Status: written 2026-12-14 against HEAD `7d9d2eb`; **R2 + R3 landed
2026-12-14** and are removed from this file per the backlog-only
convention (the landed surface lives in `docs/ui_features.md` §4.6.6
and the git history). The R1-a round landed the same day: the
generic OpenAI-compatible `reasoning_effort` path (Ollama included —
the Ollama-bound `think` knob is gone) plus the operator-configurable
capability map (`[llm].reasoning_models` / `LLM_REASONING_MODELS`,
qwen4 in the built-in families). This file now tracks what remains:
the R1 leftovers (server-side default level, capability feedback,
trace persistence, Anthropic signatures) and workstreams H
(Kilo-Code-inspired harness) and Q (editable queue).
Source: operator
feedback — (1) "how does thinking work, is it enabled? we don't see it
in the UI at all — can it be enabled and the levels changed in the UI
per model?"; (2) if thinking is on by default it is invisible in the
UI, take that into account; (3) Kilo Code
(https://github.com/Kilo-Org/kilocode) does local dev better than nagent,
especially tooling and context management — analyze it and propose how
nagent's harness can do much better for coding locally; (4) allow
editing queued messages before they are sent.

Companion plans referenced, not re-proposed: roadmap `1796658886857`
(§4 dev-on-user-projects, §5 harness, §8 P1-1/L7), W1
`1797899000000` (chat-session worktrees — the checkpoint base), P1-7
`1797854640000` (seams), X1 `1797897660000`.

## 0. Measured today (verified 2026-12-14 against `7d9d2eb`)

### 0.1 Reasoning/thinking — landed 2026-12-14; what still blocks real use

Landed (details removed per the backlog-only convention): the
per-turn `reasoning.level` request field and provider-knob mapping,
the composer Think selector with per-browser persistence, the
auto-expand/collapse pill + keep-expanded preference, the Anthropic
`thinking` block + `thinking_delta` → `delta.reasoning` stream
translation, docs, and the unit/e2e/static-asset test suite. Landed
in the follow-up round: the generic OpenAI-compatible
`reasoning_effort` path (Ollama included — Ollama's own docs list
`reasoning_effort` as the supported control on
`/v1/chat/completions`, not `think`), the operator-configurable
capability map (`[llm].reasoning_models` / `LLM_REASONING_MODELS`,
additive on the built-in families, which now include qwen4), and the
config plumbing (TOML + env + validation).

Verified gaps that still keep thinking from being used for real:

1. **No server-side default** — no `[llm]` config key for a default
   level; the level lives in per-browser localStorage, so every
   fresh profile starts at Auto (= provider default = usually no
   thinking), and there is no Settings → LLM surface for operator
   defaults.
2. **No capability feedback** — `/v1/models` carries no thinking
   hints, the selector shows all five levels for every model, and
   nothing tells the user when the resolved model dropped their
   level (fail-open is silent by design; a badge/warn is missing).
3. **Anthropic signatures** — `signature_delta` / thinking blocks
   are not re-sent on follow-up turns, so extended thinking with
   tool use loses continuity (and may be rejected in strict
   multi-turn setups).
4. **The trace is not persisted server-side** — the streaming path
   persists assistant turns with `reasoning = None` (the
   `chat_messages.reasoning` column from 0017 and the append API
   exist, but nothing fills them); after a full page reload the pill
   degrades to a trace-less bubble.
5. **Context sizing for thinking models** — Ollama's default
   `num_ctx` of 2048 cuts thinking models off mid-thought (the
   auto-continue heuristic papers over it at the cost of rounds);
   nothing nudges the operator to set `ollama_num_ctx` when a
   thinking model is selected.

### 0.2 Context management — what exists (harness comparison base)

- `estimate_prompt_tokens` + `Budget` (`context_budget.rs`),
  `auto_compact` with `max_compactions_per_turn`, reactive compaction
  after a 400 (`tool_loop.rs:483-507`), `compacted_messages` /
  `shrink_history` / `messages_to_summarize` (`1470480`), manual
  one-shot compaction: `POST /v1/chat/session/:sid/compact` +
  `chat/context-pill.js` UI with `suggest_compact` + `context_compacted`
  SSE event (`stream.js:260`), `summarize_client_tool_history` (P0-1,
  `1f72721`), `llm_visible_tool_content` summarization
  (`tool_output.rs`), client tool-history cap (`1f72721`),
  `context_usage_in_ui` (`3fc83c6`).
- Tool loop: `max_rounds` + `max_auto_continues`, `idle_timeout`,
  reasoning-truncation recovery.
- Sandboxes: project maps (H2, `0033`), diagnostics (H1), `local_fs`
  tools (`local_read_file` line windows, `local_grep` with context,
  `local_edit_file` targeted string replacement, `local_find`,
  `local_list_files`), `local_exec` with `DEV_LOOP_ALLOWED_COMMANDS` +
  `git_write_verbs` + 16 KiB head/tail output caps, run worktrees +
  per-run CI (`0030`), W1 chat-worktrees plan (`1797899000000`, not
  started).

### 0.3 Kilo Code comparison (repo reviewed 2026-12-14)

Kilo Code = open-source coding agent for VS Code / JetBrains / CLI
(MIT; CLI forked from OpenCode). README-verified surface: 500+ models
with **mid-task switching**, specialized agents (Code / Plan / Ask /
Debug + custom), **self-checking** (reviews and corrects its own work),
terminal + browser control, marketplace (agents, skills, MCP servers,
plugins), autonomous `--auto` mode for CI/CD. First-hand knowledge of
the harness (running inside it) adds:

- **Context**: automatic condensing at a threshold with a summary
  prompt (not only reactive-after-400); persistent context-window
  percentage indicator; **@-mentions** (`@file`, `@folder`, `@url`,
  `@code`, `@docs`, `@git-changes`, `@terminal`) for precise
  user-controlled context injection; codebase indexing (vector search)
  for large repos; **checkpoints** (shadow-git snapshots) with
  per-task restore.
- **Tooling**: structured edit tools (search/replace diff blocks
  instead of whole-file rewrites), `list_code_definition_names`,
  `codebase_index` (semantic), `browser_action` (Playwright E2E
  verification), `execute_command` with output truncation + problem
  detection, `task_progress` (visible todo state),
  `plan_mode_respond` (Plan/Act separation, read-only enforcement in
  Plan mode), subtasks (`new_task`, isolated context), per-mode tool
  restrictions + auto-approve rules, rules files
  (`.kilocode/rules/*.md`) glob-injected per mode/workspace.
- **Map to nagent** — what already covers it vs the real gaps:

| Kilo Code capability | nagent today | Gap |
| --- | --- | --- |
| auto condensing + budget indicator | `auto_compact` + reactive-after-400 + manual `/compact` + context pill (`suggest_compact`) | mostly covered; gap = **proactive threshold** + pre-send gate (§2.1) |
| mid-task model switching | model combo (per-send model pick) | covered |
| terminal allow/deny + auto-approve | `DEV_LOOP_ALLOWED_COMMANDS`, `git_write_verbs`, permission ladder L0–L3 | covered |
| skills / rules files | skills (per-user runbooks, prompt-block injection) | gap = **project rules auto-injection from the attached repo** (§2.5) |
| run/checkpoint isolation | run worktrees + `git pull`-back; W1 chat worktrees planned | gap = **per-turn checkpoints + restore** (§2.3, builds on W1) |
| Plan/Act modes | permission ladder only | gap = **read-only Plan mode in chat** (§2.4) |
| diff-based edits | `local_edit_file` (targeted string replacement) | covered |
| task progress list | tasks tab + run events | mostly covered |
| @-mention context injection | attachments + documents drawer | gap = **@-mentions in the composer** (§2.2) |
| codebase semantic index | `local_grep` + project maps (H2) + BM25 tool search | optional gap (heavy) — deferred |
| browser automation | none (`web_fetch` only) | heavy — deferred (flagged, not v1) |
| subtask isolation (LLM-spawned) | blueprints (static graphs, wave concurrency) | heavy — deferred (flagged, not v1) |
| self-check loop | manual test runs via `local_exec` | gap = **post-edit verify hook** (§2.7) |
| reasoning display + control | reasoning block exists; no enable/level control; Anthropic `thinking_delta` dropped | gap = §1 (this plan) |

### 0.4 Queue — what exists

`a24cad4` landed mid-turn queuing: `chat/queue.js` (`outbox` reactive
array, `enqueueMessage` / `removeFromOutbox`, `drainOutbox` with
`waitForIdle` 120 ms polling, `turnInFlight` = `chatRuntime.inflight`
|| `store.chat.paused`), `chat-composer-view.js` renders `#chat-outbox`
with a per-item ✕ remove button (`dropQueued`). **No edit path**: items
are immutable text once queued.

## 1. Workstream R — reasoning remainder (R2/R3/R5 landed)

### R1-remainder. Server-side defaults, feedback, persistence

(Landed this round: the generic OpenAI-compatible `reasoning_effort`
path — Ollama included — gated on the capability map, and the
operator-configurable `[llm].reasoning_models` /
`LLM_REASONING_MODELS` map with qwen4 in the built-in families.)

- `[llm]` config: a default reasoning level (and per-provider
  overrides) applied when the request carries no `reasoning` field;
  env-documented per AGENTS.md §5 (`docs/llm-configuration.md`).
- Verify the remaining wire shapes against live servers: OpenAI
  `reasoning_effort` on custom bases, Anthropic budget vs per-model
  limits.
- Persist the trace on the streaming path (fill
  `chat_messages.reasoning` + a duration column or reuse
  `reasoningMs` server-side) so a reload keeps the pill; then the
  R4 persistence e2e becomes writable.
- Anthropic `signature_delta` capture + re-send for multi-turn tool
  use (v1 deferred: display only).
- Surface capability: `/v1/models` entries gain a
  `reasoning: { levels: [...] }` hint; the composer selector filters
  to the selected model's levels and shows a warn/badge when the
  resolved model cannot honour the requested level (fail-open stays,
  but it stops being invisible).
- Settings → LLM: show the active server default + the capability
  map source.

### R4-remainder. Tests

- Deno verify script for the selector state machine +
  auto-expand/collapse transitions (the pure logic of
  `chat/reasoning-prefs.js` is already pinned by `static_assets.rs`).
- e2e: mock upstream emitting `delta.reasoning` → assert the
  server-persisted trace survives a reload (blocked by the
  persistence item above).

## 2. Workstream H — Kilo-Code-inspired harness for local coding

Prioritized; each item independently shippable; ties into roadmap
`1796658886857` §4/§5 where they exist. Repo DX (Makefile/CI/devcontainer)
stays out of scope by the 2026-12-21 operator decision — these are all
product-harness items.

### H1. Proactive context condensing + pre-send budget gate — M

- Today compaction is reactive (after a 400) or manual (pill click).
  Add a configurable **proactive threshold** (compact before the round
  when `estimate_prompt_tokens` exceeds X% of the window, default
  ~85%) reusing `compacted_messages` + the summary-prompt path; the
  `context_compacted` SSE event + pill already surface it.
- **Pre-send gate**: in `chat_completions` before round 0, if the
  client-sent body already exceeds the window (P0-1 caps tool content
  but not the whole history), summarize the oldest non-tool turns first
  (`shrink_history`) instead of letting the provider 400.
- Keeps the `context_compacted` contract + pill UI working. Roadmap
  tie: strengthens P1-1 (L7) but does not replace it.

### H2. @-mention context injection in the composer — M–L

- `@file:<path>`, `@folder:<path>`, `@url:<link>`, `@diff` (sandbox
  git diff), `@doc:<id>` resolved **server-side at send time**:
  files/folders read through the attached sandbox (confined roots,
  size caps, untrusted-fenced per AGENTS.md §6), URLs through the
  egress client (SSRF pre-flight), diffs via `sandboxes/diff.rs`.
- Injected as a fenced context block, never raw trust; mention chips
  render in the composer. `#chat-form` is a Vue mount point — the chip
  UI lives in the `chat-composer-view.js` template, wired after mount
  (AGENTS.md §8 item 2 trap).
- v1 scope: files / folders / url / diff (open question 4).

### H3. Per-turn checkpoints + restore in chat sessions — M (on W1)

- Build on W1 (`1797899000000`) chat-session worktrees: auto-commit a
  checkpoint **before each agent write round**
  (`local_write_file` / `local_edit_file` / `local_delete_file`) on the
  chat branch; UI "restore to checkpoint N" (one click,
  `nagentConfirm`, destructive), listing in the worktree badge /
  Sandboxes tab. Local git verbs only through the `git_wt`-shaped
  scrubbed spawns; never pushed (AGENTS.md §7 product invariant).
- Roadmap tie: P1-2. Depends on W1 phase 1.

### H4. Plan/Act mode separation in chat — M

- A "Plan" toggle restricting the toolset to read-only tools
  (`local_read_file`, `local_grep`, `local_find`, `local_list_files`,
  `web_fetch`, memory reads) until the user flips to Act; enforced
  **server-side** in the tool loop (tool-registry filter per mode), not
  client-side only. The plan the model produces can carry a verify
  step (feeds H7).
- Reuses the pending-approval plumbing for the mode flip confirmation.
  Roadmap tie: extends the permission ladder (L1 preview) with a
  conversational mode.

### H5. Project rules auto-injection from the sandbox repo — S–M

- When a sandbox is attached, read `AGENTS.md` / `CLAUDE.md` /
  `.kilo/rules` from the repo root (capped ~16 KiB, fenced) and inject
  into the system prompt (same prompt-block injection pattern as
  skills); per-sandbox opt-out. Extends the ephemeral sandbox hint
  builder.

### H6. Flagged, not v1 — browser automation + subtask isolation

Both are large bets (Playwright-style verify loop; LLM-spawned
parallel subtasks with isolated contexts). Record in roadmap §7 open
decisions; revisit after H1–H5 land. Kilo Code's marketplace /
JetBrains / CLI parity is likewise out of scope (single-binary
topology).

### H7. Self-check verify hook — S

- After a write round in a sandbox session, optionally run a configured
  verify command (project test/lint via the `local_exec` allowlist) and
  feed the result back as a bounded observation (e.g. max 1 auto-run
  per write batch) — Kilo Code's "self-checking". Config:
  `[sandboxes] verify_command` (allowlist-gated). Can fold into H4's
  plan-approval flow (the plan includes a verify step).

## 3. Workstream Q — editable queued messages (operator point 4)

### Q1. Outbox item editing — S

- `chat-composer-view.js`: add a ✎ edit button per `#chat-outbox` item
  (next to the existing ✕ `dropQueued`); click → the item enters edit
  mode: **inline textarea** in place (chosen over load-into-composer to
  preserve queue position and avoid composer state collisions).
- `chat/queue.js`: `updateOutboxItem(id, text)` — validates (trim,
  non-empty, same caps as `enqueueMessage`), replaces `item.text`
  in place (position preserved), clears the `editing` flag; items in
  edit mode are flagged `editing: true` and `drainOutbox` **waits
  while any item is editing** (order-preserving guarantee: nothing is
  sent "avant qu'il soit édité" — the drain loop checks the flag
  before each shift); Esc/cancel clears the flag, Enter/✓ saves.
- Race guard: if the drain already shifted the item (turn went idle
  between click and save), the save is a no-op with a toast "already
  sent" — no silent loss, no re-queue.
- i18n strings (`i18n.js` pattern), aria-labels/titles, CSS
  (`.chat-outbox__edit*` mirroring `__drop`), **zero comments in
  JS/CSS/HTML** (AGENTS.md §4), `[hidden]` entries if toggled
  (§8 item 3). The outbox already lives inside the
  `chat-composer-view.js` template — no new mount-point trap.
- Tests: `scripts/verify-chat-queue.ts` (Deno) for
  `updateOutboxItem` + drain-skip logic — `queue.js` imports
  `store.js`, so if that blocks a Deno import, extract the pure
  outbox logic into a testable module (the `chat-fork-core.js`
  pattern); manual smoke via `make run` (queue a message mid-turn,
  edit it, verify it sends after the turn).
- Docs: `docs/ui_features.md` queue section, same commit (§5).

## 4. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| R1-b | `[llm]` default level + Settings → LLM surface (capability map landed) | S | none |
| R1-c | server-side trace persistence + reload e2e + Deno verify script | M | R1-b |
| R1-d | Anthropic signature re-send for multi-turn tool use | S–M | none |
| R1-e | `/v1/models` capability hints + selector filtering + dropped-level warn | M | R1-b |
| H5 | sandbox rules injection | S–M | none |
| H1 | proactive compaction + pre-send gate | M | none |
| H4 | Plan/Act mode | M | none |
| H7 | self-check verify hook | S | none (folds into H4 optionally) |
| H3 | checkpoints/restore | M | W1 (`1797899000000`) |
| H2 | @-mentions | M–L | none |
| Q1 | queue item editing | S | none |

Suggested order: **Q1** → **R1-b** → **R1-e** → **H5** → **H1** →
**H4** (+H7) → **R1-c** → **R1-d** → **H3** (after W1) → **H2**.

## 5. Invariants (never regress)

- AGENTS.md §6: reasoning content is model output — fenced like any
  untrusted input when re-injected; @-mention file contents and rules
  files fenced (`<untrusted_input>`); no credential in any error path,
  log, UI line, or audit row.
- AGENTS.md §9: no new HTTP agent-dispatch routes; thinking params and
  @-mentions ride the existing `/v1/chat/completions` body; capability
  hints ride `/v1/models`.
- Provider fail-open: unknown model + reasoning request → drop the
  parameter, log debug, never 400 the user.
- Anthropic `max_tokens` must stay above `thinking.budget_tokens`
  (raise it; never silently lower the budget).
- Queue editing never loses a message silently (save = in-place
  replace; send-race = toast).
- Compaction changes keep the `context_compacted` SSE contract + the
  context-pill UI working; the e2e suites (`round_halts.rs`,
  `tool_permissions_e2e.rs`, voice integration) stay green.
- Zero-warning build, `cargo fmt` / `clippy` / `cargo audit` clean
  (§2); English-only content (§1); docs synced in the same commit
  (§5); zero comments in JS/CSS/HTML (§4); `[hidden]` + Vue
  mount-point traps respected (§8); checkpoint/restore stays local git
  verbs only, never pushed (§7 product invariant).

## 6. Open questions (operator)

1. **Reasoning default**: server-side `[llm]` default level
   (recommended: `auto` = provider default, with the operator able
   to set a floor) vs always-on for thinking-capable models?
2. **Levels per provider**: the implemented presets are Low /
   Medium / High mapped per provider (Ollama effort names, OpenAI
   effort, Anthropic budgets 2 048 / 8 192 / 16 384). Keep, or
   expose the raw budget/effort values?
3. **Dropped-level signal**: badge on the selector, toast on send,
   or debug-log only (status quo)?
4. **Trace persistence**: persist the reasoning trace server-side
   (recommended — enables reload + export fidelity) or keep it
   in-page only?
5. **@-mention v1 scope**: files / folders / url / diff (recommended)
   vs also `@code` (definition lookup)?
6. **Plan-mode read-only set**: confirm the tool list in H4 (adds
   `web_fetch` + memory reads on top of the local_fs read tools).
7. **Checkpoint granularity** (H3): per write round (recommended) vs
   per user turn vs per tool call?