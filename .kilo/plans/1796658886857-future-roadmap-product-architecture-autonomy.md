# nagent roadmap — product/UX, architecture, autonomy, dev harness

Status: re-baselined 2026-12-12 against HEAD `ddf4364`. Backlog only:
every landed item is removed rather than kept as a trophy line.
Originally written 2026-12-07 against `021b606` by four parallel analysis
agents; this is the consolidated, pruned version.

Companion plans referenced, not re-proposed: `1796633920624` (frontend
TS), `1791234616248` (UX catalogue), `1796738091518` (typed blueprint
ports), `1797897660000` (X1 session search/archive), `1797854640000`
(P1-7 seams), `1797899000000` (W1 chat-session worktrees).

**Decisions taken during review (2026-12-21):**
- The UI never executes an agent. Panels are observability only; agent
  selection stays in the server tool loop where the permission ladder
  lives. X2 is a read-only catalog. Codified as an absolute rule in
  `AGENTS.md` §9: no HTTP route may dispatch to an agent by name.
- Repo DX (Makefile dev-loop targets, CI gates, devcontainer, quick-start
  observability) is **out of scope** by operator decision.
- **PR publication policy (product):** by default the human decides — a
  dev-loop run parks on `github_create_pr`, the run view shows the diff,
  and the human approves (one-click) or not. A per-task opt-in
  (`auto_create_draft_pr`, optionally gated on green checks)
  auto-approves `github_create_pr` for that task's runs only, via the
  scoped per-`(user, task, tool, arg-pattern)` grants of §3.2 — audited,
  revocable, never a session or permanent override. Absolute in the
  product regardless of the option: PRs are always `draft: true`, the
  agent never merges, and the agent never pushes (no remote git verbs;
  the `head` branch must be human-pushed before PR creation). Rule
  layers are distinct: `AGENTS.md` §7 governs agents working on the
  nagent repo itself; the product mirrors "never push / draft-only /
  human merges" as invariants (§5–§6), while *who triggers PR creation*
  is a product decision (this bullet).

## 0. Reading guide

- **§1 product/UX** — surface, open pain points, UI backlog.
- **§2 architecture** — measured state, smells, refactor backlog.
- **§3 autonomy** — what runs on a clock/trigger, what remains.
- **§4 dev-on-user-projects** — the product's ability to work on the
  user's own codebases (sandbox, exec, GitHub writes, blueprints).
- **§5 harness (H1–H10)** — the AI dev harness as a product feature.
- **§6 invariants** — never regress. **§7 open decisions.**
- **§8 one ranked backlog** — everything above, re-ranked P0–P3.

## 1. Product & UX

### 1.1 Surface today (measured 2026-12-11)

- SPA, no build step: vendored Vue 3.5.47 ESM, hash router, **9 modes**
  (welcome, transcript, discussion, tasks, blueprints, settings,
  stories, prs, sandboxes); ~21.4k LOC first-party JS, 8.8k LOC CSS,
  1.9k-line `index.html` with 62 `<script>` tags, 23 `*-view.js`
  components, reactive `store.js` plus a legacy `window.__nagent*`
  bridge (51 files touching it).
- Panels: Welcome (2 count cards only), Transcript (voice STT),
  Discussion (chat: sessions, slash commands, attachments, streaming,
  approval cards, fork/export), Tasks, Blueprints (SVG editor + run
  view), Settings (privacy/llm/integrations/mcp/tools/skills +
  export/import), Stories, PRs, Sandboxes, chat drawers, auth portal,
  voice (external voice service, JWT). Documents exist only as a chat
  drawer.
- Integrations: GitHub (22 read-only + 4 write tools + PR dashboard),
  Shortcut (13 agents + Stories), CalDAV, email (`email_send`
  always-ask + allowlist), X, MCP (operator + per-user), memory (4
  tools + settings), local_fs/local_exec (sandboxed), web/misc. Tool
  surface uses progressive disclosure (`search_tools` + BM25).

### 1.2 Open pain points

1. **Context leak on every turn (worst):** the client stores full tool
   output in history (`chat/tools.js`) and `toWireMessages`
   (`chat-fork-core.js`) re-sends `role:"tool"` content verbatim each
   turn; only in-loop results get `llm_visible_tool_content`. A dev
   session with a few `cargo test` outputs re-sends tens of KiB per
   turn and blows the local model's window (observed: 182k prompt vs
   131k window, hard 400 — reactive `shrink_history` cannot recover
   because the kept units still carry huge tool messages). Fixes:
   proxy-side rewrite of client-sent tool content (quick win) then
   L7 server-side rebuild.
2. Sibling tool calls of a gated round are dropped without any UI
   signal (the tool loop parks on the first gated call and leaves the
   loop); the transcript does not mark them as dropped.
3. Mobile patchwork remains outside Tasks/Blueprints: wrapping tab bar,
   no drawer, no `visualViewport`, hover-only actions.
4. Theme is tracked twice (`store.ui.theme` mirroring
   `window.__nagentTheme`); CalDAV/email/X have no dashboard; settings
   has no search.
5. Settings export writes preferences, integrations, blueprints and
   tasks only — schedules and skills are not covered.

### 1.3 UI backlog

| # | Item | Effort | Depends on |
| --- | --- | --- | --- |
| N5 | Dropped-sibling warning on the approval card + `decision: "dropped"` history rows | S | `chat/tools.js`, `llm/tool_loop.rs` |
| N8 | Mobile pass (Tasks/Blueprints layouts landed): drawer sidebar, composer above keyboard, touch actions elsewhere | M | style.css, composer |
| X1 | In-session + session search/archive | S–M | none (spec `1797897660000`) |
| X2 | Agent catalog — **read-only** (names, descriptions, flags, schema; no invoke) | S–M | `/v1/agents*` exist |
| X5 | Memory browser (search/edit/re-tag) | M | new update endpoint |
| X6 | Documents as first-class tab with preview | M | `read_with_request` |
| X8 | Tool retry sentinel + citations footer | S–M | `parse_decision_prefix` |
| X9 | Per-session model/temp override + latency/token meter | S | SSE usage fields |
| L1 | Reminders/timers + Activity center | M | new table + push channel |
| L3 | Blueprint gallery/sharing, more node types | M | export exists |
| L4 | Vision attachments + maps | M–L | documents pipeline |
| L5 | PWA — needs operator sign-off | M | manifest + SW |
| L6 | Home Assistant / translate agents | M each | ServiceDef pattern |
| L7 | Server-side LLM context rebuild: rebuild the loop context from `chat_messages` instead of the client-sent body | M | needs `role: "tool"` rows + assistant `tool_calls` persisted; unblocks `output.chat_session` (§3.3 item 5) |

## 2. Architecture

### 2.1 Measured state (2026-12-12)

- 11 crates, ~166k Rust LOC; **33 migration pairs** (latest `0033_project_maps`);
  ~344 runtime `sqlx::query`, 0 compile-time macros; 241 env-var names in
  `config*`; **75** `AGENT_DESCRIPTORS` entries; **26** remaining
  `#[allow(dead_code)]`.
- Release: `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes
  ~7 MB vendor JS into the binary; voice-service hard-depends on
  `whisper-rs-backend`.
- Frontend: 62 eager `<script>` tags; no root `deno.json`, no
  `vendor/MANIFEST.json`, no layering test.
- God functions: `llm/proxy.rs` 1518 LOC with `chat_completions` at
  `proxy.rs:86`; `llm/tool_loop.rs` ~1.9k LOC with `run_tool_loop`
  taking 23 positional parameters.
- `local_fs` since `ddf4364`: one shared DFS walker with `.git` /
  build-dir / `.gitignore` skips (`detect_project_dirs`), grep context
  lines, `local_read_file` line window, `local_exec` head+tail on
  over-cap output (16 KiB tail, `LOCAL_EXEC_OUTPUT_TAIL_BYTES`);
  `local-exec-agent` + `local-write-agent` are now in `all-agents`.

### 2.2 Findings

- Duplication: `egress_config_for` still defined in 5 agent files
  (partly factored into `egress_util`); github/shortcut client
  skeletons; config mirrors in `config/agents.rs` (1.8k LOC)
  duplicating `nagent-agents` structs.
- Policy implemented in code, not data: 96 `requires_confirmation` + 67
  `untrusted_output` impls vs the descriptor table.
- Ad-hoc HTTP clients: `reqwest::Client` built inline in the github and
  shortcut crates, 8 `credentials/*` probe builders and `mcp/routes.rs`
  — timeouts/pool/UA drift between call sites.
- Mega-files mixing prod and tests (`github/mod.rs`, `permission.rs`,
  `config_file.rs`).
- Whisper worker pool serializes inference behind one mutex.

### 2.3 Refactor backlog

- **Quick wins:** dead-code removal; shared `egress_config_for`; move
  inline tests out of mega-files; frontend phase-0 (`deno.json`,
  `vendor/MANIFEST.json`, `ui-budget.sh`).
- **Medium:** config unification (drop `config/agents.rs` mirrors, ~2k
  LOC, AGENTS.md §5 doc sync over 241 env vars); shared
  `nagent_support::rest` client; extract `nagent-llm` crate +
  `tests/layering.rs`; `ToolLoopCtx` + decompose `chat_completions`;
  descriptor-driven confirmation policy; finish `__nagent*` removal,
  lazy-load heavy vendor; slim voice image; resolve `db-sqlite`/
  `db-postgres` markers. Spec: `1797854640000`.
- **Big bets (quarter-scale):** TS migration per `1796633920624`;
  trust-zone split (agent-runner binary); binary-size program; sqlx
  compile-time macros.
- **Protect:** pure `nagent-agents` + capability traits; `Db::for_user`/
  `admin`; single hardened egress client; per-agent features +
  `AGENTS=none|all`; descriptor registry + BM25 `search_tools` hard
  block; stateless voice service; on-request rate-limit sweep;
  `rust-embed` contract; the e2e test files as routing/auth contract;
  AGENTS.md §6 redaction.

## 3. Autonomy (daily assistant)

### 3.1 What exists now

- Scheduler over tasks with headless cron runs (`/api/schedules`,
  migration 0023, `source = manual|schedule|webhook` on runs).
- `daily-digest` example blueprint + headless-approval machinery:
  gated calls park as persisted `pending_approvals`, decidable via
  `POST /api/blueprints/:name/runs/:run_id/approvals/:id` or the run
  view. Delivery via the `schedules.report` column.
- HMAC webhook receiver storing `pending` `webhook_events` rows
  (rate-limited, body-capped, audit rows).
- Permission ladder L0–L3 with persistent `tool_permissions`.

### 3.2 Trust model

L0 observe → L1 preview → L2 confirm → L3 scoped autonomous grants.
Writes are never L3; `email_send` always-ask; `push` never (AGENTS.md
§7). Hard ceilings: per-run wall clock, per-user run slots, min
schedule interval, egress allowlists, sandbox roots, output caps,
secret-free audit rows. **Open:** L3 grants as per-`(user, task, tool,
arg-pattern)` scope rows on `tool_permissions` — the git-write grant is
still per-operator only. First concrete use case: the per-task
`auto_create_draft_pr` option (decisions at the top of this file).

### 3.3 Remaining autonomy work

1. Drain `webhook_events` into runs (event-driven review; the receiver
   only enqueues today).
2. Polling monitors with persisted cursors (nearly free thanks to the
   GitHub L2 ETag cache).
3. Dev loop v1 as a graph: `issue-to-pr` still ends at `output.text` —
   add a terminal `tool.github_create_pr` node, and a
   `[blueprints]`-level skill reference so a runbook can be attached to
   a graph.
4. Server→browser push (no WS today); schedules in settings export.
5. New input nodes (`input.email_inbox`, `input.caldav_today`, …) as
   `output.chat_session` / `output.email` node types (blocked on L7).

### 3.4 Autonomy risks (mitigations unchanged)

Prompt injection at scale (fence all headless inputs, never let
injected text reach an unattended approval); headless approval bypass
(scoped grants, honor opt-outs); webhook abuse (HMAC + caps + limiter);
resource exhaustion (slots, intervals, caps); L3 egress via
`web_fetch` (host allowlist, default deny); secrets in child env
(reuse `local_exec` scrub); cross-user (everything via `for_user`).

## 4. Dev on the user's projects (product side)

### 4.1 Exists

- Per-user dev sandboxes (`[sandboxes].base_dir`, Sandboxes tab, git
  clone with askpass guard + scrubbed env); `local_fs` read/write
  sandboxed; `local_exec` with `DEV_LOOP_ALLOWED_COMMANDS` (Rust, Go,
  JS/TS, Python), git read-only verbs + `git_write_verbs` grant
  (local history only, never push/fetch/pull/remote), scrubbed env,
  timeouts, output caps, `redact_argv`.
- GitHub: 22 read-only + 4 write tools (draft-only `github_create_pr`,
  confirm-on-write, never L3, never push).
- Blueprints v2: `tool.<agent>` nodes, parked approvals, args form from
  `parameters_schema`; `pr-review` / `issue-to-pr` / `daily-digest`
  examples in `docs/examples/blueprints/`.
- Skills as per-user runbooks (storage, CRUD, Settings tab,
  `load_skill`/`save_skill` pinned always-ask, prompt-block injection).
  Locked constraint: the LLM may write a skill only when the user
  explicitly asks, and `save_skill` allows no session-wide or permanent
  "always allow".

### 4.2 Open

- Per-`(user, root, task)` scoped grants (§3.2).
- Webhook deliveries wired into runs (§3.3 item 1); polling monitors.
- Per-task `auto_create_draft_pr` toggle in the task/blueprint
  settings + terminal `tool.github_create_pr` node in the `issue-to-pr`
  example (decisions at the top; folds into H5/H7).
- `[blueprints]`-level skill reference (§3.3 item 3).
- Chat-session worktrees: the agent cannot create a worktree from a
  chat session — `git_write_verbs` has no `worktree` verb. Spec:
  `1797899000000`.

## 5. Harness (H1–H10) — product feature

Goal: an AI (nagent's own agents or any external agent via the API)
drives development on the **user's** projects end-to-end: task in →
isolated run → patch + machine-checked results → draft PR → human
review → merge. (Repo-internal DX — Makefile targets, CI gates — is out
of scope by operator decision, deliberately not tracked here.)

| # | Component | Status / effort |
| --- | --- | --- |
| H5 | Intake → draft-PR loop with structured report; PR creation human-gated by default, optional per-task `auto_create_draft_pr` (draft-only, never push/merge) | open, M — builds on landed write tools |
| H7 | Headless safety rails (scoped grants + `pending_approvals` landed; writes never L3; push never; scoped-grant first use = per-task `auto_create_draft_pr`) | partly landed, M |
| H8 | Run observability (run ids in logs, `/metrics`, debug log, CI link) | open, S–M |
| H9 | Eval suite through the product API (`harness/bench/*.json`, metrics) | open, M–L |
| H10 | Checkpoint UI (run list, test output, one-click approve — diff preview already landed) | open, M — Runs view exists |

Hard rules: harness PRs are always **draft**, a human merges, the agent
never pushes (product invariant mirroring AGENTS.md §7 — the repo rule
itself governs agents working on the nagent repo, the product mirrors
it; PR *creation* is human-gated by default with the optional per-task
`auto_create_draft_pr` above); no credential in artifacts (scrubbed per
§6); every headless run bounded + audited + on isolated copies; eval
fixtures carry no real data.

## 6. Invariants (never regress)

- AGENTS.md §6: no credential in any error path, log, UI, or audit
  row; `redact_command`/`redact_argv` mandatory for new wire clients;
  `echo_on_edit = false` for secret fields.
- AGENTS.md §9: no HTTP route dispatches to an agent by name; agents
  are invoked in-process only by the tool loop and the blueprint
  runtime.
- Product invariant (mirrors AGENTS.md §7, which governs agents working
  on the nagent repo itself): the agent never pushes and never merges;
  harness PRs are always draft; commits in autonomous runs only on
  explicit user instruction.
- Fail-closed allowlists everywhere (egress SSRF, integration hosts,
  local_fs roots, email recipients, MCP hosts).
- Untrusted-input fences on all external content fed to the LLM,
  including webhook payloads and PR diffs.
- Per-user scoping of every table/route/agent call; audit rows carry
  names/statuses/outcomes only.
- Voice service stays stateless, JWT-gated, concurrency-capped.
- Zero-warning build; `cargo fmt`, `clippy`, `audit` clean (AGENTS.md §2).
- English-only content (§1); docs synced in the same commit for any
  build/runtime/config change (AGENTS.md §5).
- The e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`, voice
  integration) are the contract and stay green through every refactor.

## 7. Open decisions for the operator

1. TS migration timing relative to new panels (X2/X4/X6).
2. PWA (L5) and vendor-out-of-embed need sign-off.
3. `db-sqlite`/`db-postgres` markers: real cfg-gated drivers or delete.
4. Trust-zone split: after the run model proves itself in §3.
5. Cross-user/shared blueprints and schedules: out of v1 scope.
6. Whether automation may ever extend to pushing the branch itself
   (deferred; see item 8).
7. Eval scope (H9): product API only, or also in-repo bench tasks?
8. May `auto_create_draft_pr` ever extend to pushing the branch from
   the sandbox? Requires a remote-credential story (askpass guard +
   scoped token); deliberately out of v1 — no remote git verb exists.

## 8. Ranked backlog (everything above, one list)

Criterion, re-weighted 2026-12-12 toward **local agentic dev on small
context windows**: tokens/context saved per dev session and wall-clock
turns avoided ÷ effort. P0 = start now.

| Rank | Item | Why now | Effort |
| --- | --- | --- | --- |
| **P0-1** | Context leak quick win: in `llm/proxy.rs`, rewrite client-sent `role:"tool"` `content` through `llm_visible_tool_content` before forwarding (untrusted input, same rules as in-loop results) | Kills the observed 182k-vs-131k hard 400 today; makes reactive `shrink_history` effective again | S |
| **P0-2** | N5 dropped-sibling warning on the approval card (+ `decision: "dropped"` history rows) | Daily leverage in the chat, the main surface | S |
| **P1-1** | L7 server-side LLM context rebuild: persist `role:"tool"` rows + assistant `tool_calls`, rebuild the loop context from `chat_messages` instead of the client body | Durable fix for the leak; unblocks `output.chat_session` (§3.3 item 5) | M |
| **P1-2** | W1 chat-session worktrees (`1797899000000`) | Isolated per-session work in chat — the base of local agentic dev | M |
| **P1-3** | X1 (session search/archive), X2 (read-only catalog), X8, X9 | Depth in the main panels; X1 helps navigate long dev sessions | M |
| **P1-4** | Config unification (drop `config/agents.rs` mirrors, ~2k LOC) | Fewer files to touch per agent/config knob | M |
| **P1-5** | P1-7 seams: shared `nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim voice image (`1797854640000`) | Cleaner seams for everything after | M |
| **P1-6** | Frontend globals removal, `useStatus`, lazy vendor, descriptor-driven confirmation policy | Smaller transfers, reviewable security policy | M |
| **P1-7** | Dev loop v1: terminal `tool.github_create_pr` node + `[blueprints]` skill reference | The full autonomous dev loop, behind human checkpoints | L |
| **P2-1** | §3.3: webhook→runs drain + polling monitors with cursors | Scale of autonomy beyond the daily loop | M |
| **P3-1** | X5–X6, L1, L3–L6 (memory browser, documents tab, activity center, gallery, vision/maps, PWA, HA/translate) | Breadth once the core loop is solid | M each |
| **P3-2** | H5, H8, H9, H10: intake→draft-PR loop (human-gated by default, optional per-task `auto_create_draft_pr`), observability, eval, checkpoint UI | End-to-end harness, measured | M–L |
| **P3-3** | Axis-2 big bets: TS migration, trust-zone split, binary-size program, sqlx macros | Quarter-scale maintainability/security | L |

Out of scope by operator decision (2026-12-21): repo DX — Makefile
dev-loop targets, CI gates, devcontainer, `docs/development.md`,
`.env.example`, quick-start observability (`make logs`), nextest.
