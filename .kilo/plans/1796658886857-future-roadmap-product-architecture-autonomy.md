# nagent roadmap — product/UX, architecture, autonomy, dev harness

Status: re-baselined 2026-12-21 against HEAD `93be99e` (skills
subsystem + invoke-route deletion committed). Originally written
2026-12-07 against `021b606` by four parallel analysis agents; this
file is now the consolidated, pruned version.

**Landed since 2026-12-07** (no longer backlog): scheduler core with
headless cron runs and `schedules.report`; HMAC webhook receiver
(`POST /api/webhooks/:source`, pending rows only — draining into runs
is still open); `daily-digest` blueprint with parked approvals;
blueprints v2 `tool.<agent>` nodes + editor args form + `pr-review` /
`issue-to-pr` examples; sandboxed `local_write_file` / `local_edit_file`;
per-user dev sandboxes (Sandboxes tab, repo clone); `local_exec`
dev-loop profile incl. Go toolchain + scoped git-write verbs; the four
scope-limited GitHub write tools (draft-only, confirm-on-write, never
L3, never push); CI-log tools; Ctrl+K palette; English UI sweep; docs
drift fix; the full skills subsystem per plan 1796053196518 (migration
`0026_skills`, `/api/skills` CRUD, Settings → Skills tab,
`load_skill`/`save_skill` with the always-ask pin, prompt-block
injection + kill-switch) and the outright deletion of
`POST /v1/agents/:name/invoke` (P0-1) — both committed in `93be99e`.
Companion plans referenced, not re-proposed: `1796053196518`
(skills — re-anchored to this tree on 2026-12-21), `1796633920624`
(frontend TS), `1791234616248`, `1796738091518`,
`1796922474025` (server-side chat sessions — the concrete migration
behind L7), and the older ones.

**Decisions taken during review (2026-12-21):**
- The UI never executes an agent. Panels are observability only; agent
  selection stays in the server tool loop where the permission ladder
  lives. X2 is a read-only catalog.
- Repo DX (Makefile dev-loop targets, CI gates, devcontainer, quick-start
  observability) is **out of scope** by operator decision 2026-12-21 —
  removed from the backlog.
- **`POST /v1/agents/:name/invoke` must be removed (absolute priority,
  P0-1 below).** Recorded as an absolute rule in `AGENTS.md` §9: no
  HTTP route may dispatch to an agent by name; agents are invoked
  in-process only by the tool loop and the blueprint runtime. The
  route (added 2026-09-25 as a curl/test surface) bypasses
  `requires_confirmation` (consulted only at `tool_loop.rs:1109`,
  `blueprints/runtime.rs:625,671`); its only production caller is
  `maybeFetchLinkPreview` (`chat/render.js:623`, read-only
  `link_preview`), the rest is e2e tests (15 calls, all read-only) and
  curl. Replacement for link preview: a dedicated endpoint
  `POST /api/chat/link-preview` (auth + CSRF, fixed handler, fixed
  `link_preview` agent, in-process invoke, returns the preview object
  directly); `chat/render.js` switches to it. **Implemented and
  committed in `93be99e`: the invoke handler, re-export, and route
  are deleted outright — no `test-util` variant exists either
  (operator decision: the code must never exist, in any build).**
  Affected e2e tests were migrated to in-process `agent.invoke` calls;
  only the HTTP status-mapping assertions (400/404) were dropped.
- **PR publication policy (product, decided 2026-12-21):** by default
  the human decides — a dev-loop run parks on `github_create_pr`, the
  run view shows the diff, and the human approves (one-click) or not.
  A per-task opt-in (`auto_create_draft_pr`, optionally gated on green
  checks) auto-approves `github_create_pr` for that task's runs only,
  via the scoped per-`(user, task, tool, arg-pattern)` grants of §3.2 —
  audited, revocable, never a session or permanent override. Absolute
  in the product regardless of the option: PRs are always
  `draft: true`, the agent never merges, and the agent never pushes (no
  remote git verbs; the `head` branch must be human-pushed before PR
  creation). Rule layers are distinct: `AGENTS.md` §7 governs agents
  working on the nagent repo itself; the product mirrors "never push /
  draft-only / human merges" as product invariants (§5–§6), while *who
  triggers PR creation* is a product decision (this bullet).
- **Diff review in the UI before publish (decided 2026-12-21):** the
  run view and the Sandboxes tab get a Diff tab fed by a read-only
  `git diff base...HEAD` endpoint on the run
  (`GET /api/blueprints/:name/runs/:run_id/diff`) and on the sandbox
  (`GET /api/sandboxes/:id/diff?base=…`) — capped, JSON file list +
  hunks, HTML-escaped rendering — plus a patch export download. This is
  the pre-publish review surface for the human push (H3/H10).

## 0. Reading guide

- **§1 product/UX** — what ships, open pain points, UI backlog.
- **§2 architecture** — measured state, smells, refactor backlog.
- **§3 autonomy** — what already runs on a clock/trigger, what remains.
- **§4 dev-on-user-projects** — the product's ability to work on the
  user's own codebases (sandbox, exec, GitHub writes, blueprints).
- **§5 harness (H1–H10)** — the AI dev harness as a product feature.
- **§6 invariants** — never regress. **§7 open decisions.**
- **§8 one ranked backlog** — everything above, re-ranked P0–P3. Start there.

## 1. Product & UX

### 1.1 Surface today (measured 2026-12-21)

- SPA, no build step: vendored Vue 3.5.47 ESM, hash router, **9 modes**
  (welcome, transcript, discussion, tasks, blueprints, settings,
  stories, prs, sandboxes); ~19.6k LOC first-party JS, 8.5k LOC CSS,
  1.9k-line `index.html` with 58 `<script>` tags, 21 `*-view.js`
  components, reactive `store.js` plus a legacy `window.__nagent*`
  bridge (66 distinct globals across 55 files).
- Panels: Welcome (2 count cards only), Transcript (voice STT),
  Discussion (chat: sessions, slash commands, attachments, streaming,
  approval cards, fork/export), Tasks, Blueprints (SVG editor + run
  view), Settings (privacy/llm/integrations/mcp/tools + export/import),
  Stories, PRs, Sandboxes, chat drawers, auth portal, voice (external
  voice service, JWT).
- Integrations: GitHub (22 read-only + 4 write tools + PR dashboard),
  Shortcut (13 agents + Stories), CalDAV, email (`email_send`
  always-ask + allowlist), X, MCP (operator + per-user), memory (4
  tools + settings), local_fs/local_exec (sandboxed), web/misc. Tool
  surface uses progressive disclosure (`search_tools` + BM25).

### 1.2 Open pain points

1. Welcome lands empty (2 cards); no recent sessions/runs/quick actions.
2. No live partial transcripts (`audio.js` decodes them, no view consumes).
3. No global toast/error surface (`showToast` only writes `#chat-status`).
4. Two approval surfaces (inline card + legacy `#chat-approval-modal`);
   sibling tool calls dropped silently on a gated round.
5. Session-id conflation after fork (one `X-Chat-Session-Id` per browser).
6. Mobile patchwork: wrapping tab bar, no drawer, no `visualViewport`,
   hover-only actions.
7. PRs/Stories lack detail views, filters, sort, bulk actions;
   Tasks/Blueprints editor desktop-only.
8. Theme tracked twice (`store.ui.theme` vs `window.__nagentTheme`);
   CalDAV/email/X have no dashboard; documents only in the chat sidebar;
   settings has no search.
9. No i18n layer at all (the English sweep landed; only the dictionary
   is missing).

### 1.3 UI backlog

| # | Item | Effort | Depends on |
| --- | --- | --- | --- |
| N1 | Minimal i18n `t()` dictionary | S | none |
| N4 | Streaming partial transcripts (Transcript + voice bubble) | S | `audio.js` decodes partials |
| N5 | Single approval surface; warn on dropped sibling calls | S | `chat/tools.js` |
| N6 | Global toast/error surface | S | new small module |
| N7 | Welcome as real home: recent sessions/runs, suggestions from `/v1/agents` | S | welcome.js |
| N8 | Mobile pass: drawer sidebar, composer above keyboard, touch actions | M | style.css, composer |
| X1 | In-session + session search/archive | S–M | none |
| X2 | Agent catalog — **read-only** (names, descriptions, flags, schema; no invoke) | S–M | `/v1/agents*` exist |
| X3 | PR detail drawer + saved filters; Stories filters/sort/group | M | existing endpoints |
| X4 | Calendar / Mail / X dashboard tabs | M each | new pure-API endpoints |
| X5 | Memory browser (search/edit/re-tag) | M | new update endpoint |
| X6 | Documents as first-class tab with preview | M | `read_with_request` |
| X8 | Tool retry sentinel + citations footer | S–M | `parse_decision_prefix` |
| X9 | Per-session model/temp override + latency/token meter | S | SSE usage fields |
| L1 | Reminders/timers + Activity center | M | new table + push channel |
| L2 | Skills UI — **landed in `93be99e`** (plan 1796053196518); only polish + `[blueprints]` skill reference remain | — | skills table |
| L3 | Blueprint gallery/sharing, more node types | M | export exists |
| L4 | Vision attachments + maps | M–L | documents pipeline |
| L5 | PWA — needs operator sign-off | M | manifest + SW |
| L6 | Home Assistant / translate agents | M each | ServiceDef pattern |
| L7 | Server-side chat sessions (plan `1796922474025`): server persists user/assistant messages at turn boundaries while SSE streams live, read path flips from localStorage to `GET /v1/chat/sessions` + `GET .../messages`, LLM context rebuilt server-side, fork copies server-side — fixes the per-browser session-id conflation | M | plan `1796922474025`; unblocks `output.chat_session` (§3.3 item 5) and H6 |

## 2. Architecture

### 2.1 Measured state (2026-12-21)

- 11 crates, ~137k Rust LOC; `nagent-server` 69k, `nagent-agents` 39k
  (11.8k inline tests); 551 locked packages; **26 migration pairs**;
  216 runtime `sqlx::query`, 0 compile-time macros; 154 env vars.
- **73** `AGENT_DESCRIPTORS` entries; **27** remaining
  `#[allow(dead_code)]`.
- Release: `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes
  ~7 MB vendor JS into the binary; voice-service hard-depends on
  `whisper-rs-backend`.
- Frontend: 58 eager `<script>` tags; no root `deno.json`, no
  `vendor/MANIFEST.json`, no layering test.

### 2.2 Findings

- Duplication: `egress_config_for` in 5 agent files (partly factored
  into `egress_util`); github/shortcut client skeletons; config mirrors
  in `config/agents.rs` (1.7k LOC) duplicating `nagent-agents` structs.
- God functions: `llm/proxy.rs::chat_completions` (~600 LOC),
  `run_tool_loop` takes 19 parameters.
- Policy as code: 76 `requires_confirmation` + 56 `untrusted_output`
  impls vs the descriptor table — the direct-invoke route that ignored
  the trait was removed 2026-12-21 (§7 item 1).
- Mega-files mixing prod and tests (`github/mod.rs`, `permission.rs`,
  `config_file.rs`).
- Whisper worker pool serializes inference behind one mutex.

### 2.3 Refactor backlog

- **Quick wins:** dead-code removal; shared `egress_config_for`; move
  inline tests out of mega-files; frontend phase-0 (`deno.json`,
  `vendor/MANIFEST.json`, `ui-budget.sh`).
- **Medium:** config unification (drop `config/agents.rs` mirrors, ~2k
  LOC, AGENTS.md §5 doc sync over 154 env vars); shared
  `nagent_support::rest` client; extract `nagent-llm` crate +
  `tests/layering.rs`; `ToolLoopCtx` + decompose `chat_completions`;
  descriptor-driven confirmation policy; finish `__nagent*` removal,
  lazy-load heavy vendor; slim voice image; resolve `db-sqlite`/
  `db-postgres` markers.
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

### 3.1 What exists now (landed)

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
3. Dev loop v1 on the landed `tool.*` nodes (`issue-to-pr` example
   exists but stops at `output.text` — add a terminal
   `tool.github_create_pr` node; skills runbooks landed in `93be99e`,
   only the `[blueprints]`-level skill reference remains).
4. Server→browser push (no WS today); schedules in settings export.
5. New input nodes (`input.email_inbox`, `input.caldav_today`, …) as
   `output.chat_session` / `output.email` node types.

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

### 4.2 Open

- Skills as per-user runbooks — **landed in `93be99e`** per plan
  1796053196518 (storage + CRUD + Settings tab + `load_skill`/
  `save_skill` + prompt block); only the `[blueprints]`-level skill
  reference remains. Locked constraint (2026-12-21):
  the LLM may write a skill only when the user explicitly asks, and
  `save_skill` is pinned always-ask — per-call approval card only,
  `allow_session_override() = false` + `allow_permanent_override() =
  false`, so no session-wide or permanent "always allow" can ever
  skip it; with the direct-invoke route removed (AGENTS.md §9, P0-1)
  there is no URL path that could bypass the card either (details in
  plan 1796053196518 §2.3/§4).
- Per-`(user, root, task)` scoped grants (§3.2).
- Webhook deliveries wired into runs (§3.3 item 1); polling monitors.
- Run isolation (H3): no worktree/snapshot today — runs execute inside
  the sandbox root directly.
- Run/sandbox diff endpoint + Diff tab in the run view and Sandboxes
  tab (review the patch in the UI before the human push) + patch
  export artifact (decisions at the top; folds into H3/H10).
- Per-task `auto_create_draft_pr` toggle in the task/blueprint
  settings + terminal `tool.github_create_pr` node in the `issue-to-pr`
  example (decisions at the top; folds into H5/H7).

## 5. Harness (H1–H10) — product feature

Goal: an AI (nagent's own agents or any external agent via the API)
drives development on the **user's** projects end-to-end: task in →
isolated run → patch + machine-checked results → draft PR → human
review → merge. (Repo-internal DX — Makefile targets, CI gates — is out
of scope by operator decision, deliberately not tracked here.)

| # | Component | Status / effort |
| --- | --- | --- |
| H1 | Structured feedback contract (`local_exec` envelope exists; add JSON run events + `file:line` extraction) | open, S–M |
| H2 | Cached project map per allowed root (detected build/test/lint) | open, M |
| H3 | Run isolation (server-side `git worktree`/branch or snapshot; diff as artifact + run/sandbox diff endpoint feeding the UI Diff tab before the human push) | open, M–L — no isolation today |
| H4 | User's CI as the gate (local checks via `local_exec` + `github_list_workflow_runs` / `github_get_job_log` landed) | open, M |
| H5 | Intake → draft-PR loop with structured report; PR creation human-gated by default, optional per-task `auto_create_draft_pr` (draft-only, never push/merge) | open, M — builds on landed write tools |
| H6 | Async run/report API (`?async=1` → run id; `GET /api/runs/:id` JSON events + artifacts; approve endpoint) | open, M — runs are SSE-only today |
| H7 | Headless safety rails (scoped grants + `pending_approvals` landed; writes never L3; push never; scoped-grant first use = per-task `auto_create_draft_pr`) | partly landed, M |
| H8 | Run observability (run ids in logs, `/metrics`, debug log, CI link) | open, S–M |
| H9 | Eval suite through the product API (`harness/bench/*.json`, metrics) | open, M–L |
| H10 | Checkpoint UI (run list, diff preview as the pre-publish review surface, test output, one-click approve) | open, M — Runs view exists |

Hard rules: harness PRs are always **draft**, a human merges, the agent
never pushes (product invariant mirroring AGENTS.md §7 — the repo rule
itself governs agents working on the nagent repo, the product mirrors
it; PR *creation* is human-gated by default with the optional per-task
`auto_create_draft_pr` above); no credential in artifacts (scrubbed per
§6);
every headless run bounded + audited + on isolated copies; eval
fixtures carry no real data.

## 6. Invariants (never regress)

- AGENTS.md §6: no credential in any error path, log, UI, or audit
  row; `redact_command`/`redact_argv` mandatory for new wire clients;
  `echo_on_edit = false` for secret fields.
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

1. **Decided and implemented (committed in `93be99e`) — `POST
   /v1/agents/:name/invoke` is deleted outright** (absolute rule,
   AGENTS.md §9, P0-1 below): handler, `llm::agent_invoke` re-export,
   and route mount all removed, no `test-util` variant. Agents are
   invoked in-process only by the tool loop (`tool_loop.rs:1193`) and
   the blueprint runtime (`runtime.rs:719`). Link preview now goes
   through the dedicated `POST /api/chat/link-preview` (fixed handler,
   fixed `link_preview` agent, in-process invoke, preview object in the
   response body, auth + CSRF); `chat/render.js` switched. E2e tests
   migrated to in-process invoke; only HTTP status-mapping assertions
   were dropped. Docs synced (`docs/architecture.md`, README curl
   examples removed) per AGENTS.md §5.
2. TS migration timing relative to new panels (X2/X4/X6).
3. PWA (L5) and vendor-out-of-embed need sign-off.
4. `db-sqlite`/`db-postgres` markers: real cfg-gated drivers or delete.
5. Trust-zone split: after the run model proves itself in §3.
6. Cross-user/shared blueprints and schedules: out of v1 scope.
7. **Decided 2026-12-21 — PR publication policy:** default human-gated
   (diff in the run view → approve → draft PR); optional per-task
   `auto_create_draft_pr` auto-creates the **draft** PR for that task's
   runs only (scoped grant, audited, revocable, never session/permanent
   override). No auto-merge ever (`draft: true` hardcoded); push stays a
   human action. Whether automation may ever extend to pushing the
   branch itself is deferred (see item 10).
8. Harness API shape (H6): extend `/api/blueprints/:name/run` +
   `/api/tasks` with async JSON, or a dedicated `/api/harness/*`?
9. Eval scope (H9): product API only, or also in-repo bench tasks?
10. May `auto_create_draft_pr` ever extend to pushing the branch from
    the sandbox? Requires a remote-credential story (askpass guard +
    scoped token); deliberately out of v1 — no remote git verb exists.

## 8. Ranked backlog (everything above, one list)

Criterion: weekly productivity gain (for the nagent developer and for
autonomous work done through nagent) ÷ effort. P0 = start now.

| Rank | Item | Why now | Effort |
| --- | --- | --- | --- |
| **P0-1 (absolute, done, committed `93be99e`)** | `POST /v1/agents/:name/invoke` deleted outright (AGENTS.md §9; §7 item 1); link preview moved to dedicated `POST /api/chat/link-preview` (`link_preview.rs` + `chat/render.js`), e2e tests migrated in-process, docs synced | Absolute rule: no agent dispatch by URL in any build. Removes the unapproved-write path before any harness API work | S |
| **P0-2** | H6: async headless run API (JSON events + artifacts + approve) — parked-approval half already landed | The product-side contract every external agent needs; unblocks H1/H5/H9 | M |
| **P0-3 (done in `93be99e`)** | Skills subsystem per plan 1796053196518 — landed; only the `[blueprints]`-level skill reference remains (tracked under P1-5) | Was the hard blocker for dev-loop runbooks (§4.2) | — |
| **P0-4** | N4 partial transcripts, N5 single approval surface, N6 toasts, N7 welcome home | Daily leverage in the chat, the main surface | S–M |
| **P1-1** | H1 + H2: JSON run events with `file:line` + cached project map per root | Makes agent loops on user projects deterministic | S–M |
| **P1-2** | Config unification (drop `config/agents.rs` mirrors, ~2k LOC) | Fewer files to touch per agent/config knob | M |
| **P1-3** | X1, X2 (read-only catalog), X3, X8, X9 | Depth in the main panels | M |
| **P1-4** | H3 + H4: run isolation (worktree/snapshot) + run/sandbox diff endpoint + Diff tab in the UI (pre-publish review) + patch export + user-CI gate | Safety + reviewable patch before the human push; "green" before anything lands on user repos | M–L |
| **P1-5** | Dev loop v1 on `tool.*` nodes + skills runbooks wired into graphs | The full autonomous dev loop, behind human checkpoints | L |
| **P1-6** | Frontend globals removal, `useStatus`, lazy vendor, descriptor-driven confirmation policy | Smaller transfers, reviewable security policy | M |
| **P1-7** | Shared `nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim voice image | Cleaner seams for everything after | M |
| **P2-1** | §3.3: webhook→runs drain + polling monitors with cursors | Scale of autonomy beyond the daily loop | M |
| **P3-1** | X4–X6, L1–L7 (dashboards, memory browser, documents tab, activity center, skills UI polish, PWA, HA/translate) | Breadth once the core loop is solid | M each |
| **P3-2** | H5, H8, H9, H10: intake→draft-PR loop (human-gated by default, optional per-task `auto_create_draft_pr`; terminal `tool.github_create_pr` node in `issue-to-pr`), observability, eval, checkpoint UI with diff preview | End-to-end harness, measured | M–L |
| **P3-3** | Axis-2 big bets: TS migration, trust-zone split, binary-size program, sqlx macros | Quarter-scale maintainability/security | L |

Out of scope by operator decision (2026-12-21): repo DX — Makefile
dev-loop targets, CI gates, devcontainer, `docs/development.md`,
`.env.example`, quick-start observability (`make logs`), nextest.
