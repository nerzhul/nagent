# nagent future roadmap — four axes: product/UX, architecture, autonomous assistant, dev experience

Status: written 2026-12-07 against HEAD `021b606`, extended the same
day with Axis 4 and the productivity ranking in §8; Axis 4 was reworked
the same day to cover the *product's* dev experience (nagent developing
autonomously on the user's projects), P0-5 / P0-6 are implemented
(uncommitted) in the working tree, and §9 (added later the same day,
reworked to be product-only) details the AI dev harness that nagent
ships for user projects. Produced by four parallel analysis
agents (PO + design lead, senior Rust/frontend architect, PO for the
autonomous-assistant vision, DX reviewer) over the tree at that commit;
this file consolidates their findings into one sequenced roadmap.
Update: the P0-3 scheduler core is implemented — schedules bound to
tasks (`UNIQUE(user_id, task_id)`, migration 0023), boot supervisor with
claim-before-run and no catch-up, headless `execute_run` shared with the
SSE run handler, `/api/schedules` + `/api/tasks/:name/schedule*` routes,
Tasks-tab Schedule UI, cron parser in `nagent-support` (no new dep).
`pending_approvals` table exists; its approve/deny routes land with
blueprints v2 (S2). Existing plans in `.kilo/plans/` (`architecture-restructure.md`,
`1796633920624-frontend-vue-typescript.md`, `1791234616248-…`,
`1796053196518-…`, `1796022909851-…`, `1790431966511-…`,
`1795942354379-…`) are referenced, not re-proposed.

## 0. How to read this plan

- **Axis 1 — product & UX**: inventory of the existing panels, pain
  points found in the code, new feature ideas, prioritized roadmap.
- **Axis 2 — architecture**: measured state, duplication/smells,
  consolidation candidates, perf/scalability/resource-cost levers,
  prioritized roadmap.
- **Axis 3 — autonomous daily assistant**: how nagent becomes a
  server-resident per-user agent that runs on a clock and on triggers
  to automate development and review as far as safely possible.
- **Axis 4 — the product's developer experience**: what nagent (the
  product) is missing to develop autonomously on the *user's* own
  projects — sandboxed code write/exec, dev-loop blueprints, review
  tooling. (The repo-internal DX items — Makefile targets, CI gates,
  devcontainer — were reclassified under Axis 2, see §8 P0-1/P0-2.)
- **§9 — AI dev harness (product feature)**: what nagent must ship so
  that an AI (its own agents, or any external agent through the API)
  can drive development on the *user's* projects end-to-end and
  verifiably — structured run API, isolated runs, safety rails, eval.
  (The repo-internal tooling used to build nagent itself — Makefile
  targets, CI gates, devcontainer — is repo DX, tracked at §8
  P0-1/P0-2, and is deliberately not part of §9.)
- §5 merges the four axes into one phased sequence with dependencies.
  §6 lists the invariants that must never regress. §7 lists the open
  decisions for the operator. §8 re-ranks every item by productivity
  impact (P0–P3) — start there. §9 is the harness view on top.

## 1. Axis 1 — Product & UX (PO + design lead)

### 1.1 Current surface (measured)

- SPA with no build step: vendored Vue 3.5.47 ESM, hash router, 8
  modes; ~31k LOC first-party JS (58 root files + `chat/` cluster of
  14 files), 8.5k LOC CSS, 1.9k-line `index.html` with 57 `<script>`
  tags, 21 `*-view.js` components, reactive `store.js` plus a legacy
  `window.__nagent*` bridge still referenced by 45 files.
- Panels: Welcome (2 count cards only), Transcript (voice STT),
  Discussion (chat: sessions, slash commands, attachments, streaming,
  approval cards, widgets, fork/export), Tasks, Blueprints (SVG node
  editor + run view), Settings (privacy/llm/integrations/mcp/tools +
  export/import), Stories (Shortcut dashboard, conditional), PRs
  (GitHub dashboard, conditional), chat integrations drawer, auth
  portal, voice (STT/TTS cross-cutting, JWT to external voice service).
- Integrations: GitHub (20 read-only agents + pure-API PR dashboard),
  Shortcut (13 agents incl. `shortcut_create_story` with `preview:true`
  + Stories dashboard), CalDAV (5 tools, chat-only), email (5 tools,
  `email_send` always-ask + recipient allowlist, chat-only), X
  (timeline, chat-only), MCP (operator + per-user, settings UI), memory
  (4 tools + settings list), local_fs/local_exec (sandboxed), web/misc
  agents. LLM tool surface uses progressive disclosure (`search_tools`
  + BM25 pre-select + per-session discovered set).

### 1.2 Pain points found in the code

1. Mixed-language UI: French strings hardcoded in `chat/tools.js`,
   `chat-messages-view.js`, `vue-components.js`, `index.html`; no i18n
   layer at all; violates AGENTS.md §1 and confuses users (the
   reply-language picker only steers LLM output).
2. Doc drift: `docs/ui_features.md` claims no light theme (one ships),
   references non-existent files, denies features that exist —
   AGENTS.md §5 treats this as a bug.
3. Welcome lands empty (2 cards); no recent sessions/runs/quick actions.
4. No live partial transcripts (received but discarded); voice UI
   feels dead while speaking (plan A1 open).
5. No global toast/error surface; stream/WS/upload errors are inline
   only.
6. Two parallel approval surfaces (inline card + legacy
   `#chat-approval-modal`); sibling tool calls dropped silently when a
   round pauses on a gated call.
7. Server session-id conflation after fork (one `X-Chat-Session-Id`
   per browser).
8. Mobile is a patchwork: wrapping tab bar, no drawer, no
   `visualViewport` handling, hover-only bubble actions (plan A7 open).
9. PRs/Stories tabs lack detail views, filters, sort, bulk actions;
   Tasks/Blueprints editor is desktop-only.
10. Theme tracked in two places (`store.ui.theme` vs
    `window.__nagentTheme`); CalDAV/email/X have zero dashboard UI;
    documents live only in the chat sidebar; settings has no search.

### 1.3 Axis-1 roadmap

| # | Item | Value | Effort | Depends on |
| --- | --- | --- | --- | --- |
| N1 | English-only sweep + minimal i18n `t()` dictionary | High (daily papercut + §1 compliance) | S | none |
| N2 | Fix `docs/ui_features.md` drift | Medium (§5) | S | none |
| N3 | Command palette (Ctrl+K): modes, sessions, tasks, blueprints, settings | High discoverability | S–M | router, `__nagentChat` |
| N4 | Streaming partial transcripts (Transcript + chat voice bubble) | High (plan A1) | S | `audio.js` already decodes partials |
| N5 | Single approval surface (retire legacy modal); warn on dropped sibling calls | Medium (consent clarity) | S | `chat/tools.js` |
| N6 | Global toast/error surface | Medium | S | new small module |
| N7 | Welcome as real home: recent sessions/runs, prompt suggestions from `/v1/agents` | Medium | S | welcome.js |
| N8 | Mobile pass: drawer sidebar, composer above keyboard, visible touch actions | High on phones (plan A7) | M | style.css, composer |
| X1 | In-session + session search/archive (A4/A6) | High | S–M | none |
| X2 | Agent catalog panel with safe invoke (`/v1/agents*`) | High | M | routes exist |
| X3 | PR detail drawer + saved filters; Stories filters/sort/group | Med–High | M | existing endpoints |
| X4 | Calendar / Mail / X dashboard tabs (pure-API pattern like PRs/Stories) | High for those users | M each | new pure-API endpoints |
| X5 | Memory browser (search/edit/re-tag) | Medium | M | new update endpoint |
| X6 | Documents as first-class tab with preview | Medium | M | `read_with_request` |
| X7 | ~~Task scheduling (cron)~~ done — schedules on tasks + Tasks-tab Schedule UI landed with the P0-3 scheduler core; unified run history with `source` badges partial | — | — | — |
| X8 | Tool retry sentinel + citations footer (C6/C3) | Medium | S–M | `parse_decision_prefix` |
| X9 | Per-session model/temperature override + latency/token meter | Medium | S | SSE usage fields |
| L1 | Reminders/timers + Activity center (B1/B6) | High | M | new table + push channel |
| L2 | User skills UI (plan 1796053196518) | High | M–L | skills table |
| L3 | Blueprint gallery/sharing, more node types | Medium | M | export exists |
| L4 | Vision attachments + maps (B8/B9) | Medium | M–L | documents pipeline |
| L5 | PWA (A8) — needs operator sign-off | Low–Med | M | manifest + SW |
| L6 | Home Assistant / translate agents (B3/B7) | Medium | M each | proven ServiceDef pattern |
| L7 | Fix per-browser session-id conflation after fork | Medium (correctness) | M | chat_sessions rework |

## 2. Axis 2 — Architecture (senior Rust + frontend architect)

### 2.1 Measured state

- 11 crates, ~137k Rust LOC; `nagent-server` 69k (48k src + 21k tests,
  19 features), `nagent-agents` 39k (11.8k inline `#[cfg(test)]`),
  551 locked packages, 22 migration pairs, 216 runtime `sqlx::query`
  calls with 0 compile-time macros, 154 env vars, ~1,409 tests.
- Release: `lto="thin"`, `codegen-units=1`, `strip`; `rust-embed` bakes
  ~7 MB of vendor JS (vad 6.1 MB) into the server binary; voice-service
  hard-depends on `whisper-rs-backend` (cmake/libclang even for mocks).
- Frontend: 57 eager `<script>` tags; no root `deno.json`, no
  `vendor/MANIFEST.json`, no layering test — restructure-plan package H
  phase 0 and TS-plan phase 0 have not landed.

### 2.2 Findings (with refs)

- Duplication: 8 hand-written `FromRef` newtypes (`state.rs:380-665`,
  ~285 LOC); ~10 cfg-pair probe-router blocks (`http/mod.rs`);
  `egress_config_for` verbatim in 5 agent files; `nagent-github` /
  `nagent-shortcut` client skeletons duplicated; both L1 caches are
  unbounded `Arc<Mutex<HashMap>>` with TTL-check-on-read but no eviction
  (`nagent-support::ttl_map` already exists and is bounded);
  `setup_espeak_data_dir` duplicated server/voice-service; config mirrors
  in `config/agents.rs` (1.6k LOC) + `From` impls duplicate
  `nagent-agents` config structs.
- God functions: `llm/proxy.rs::chat_completions` (~600 LOC of mixed
  concerns), `run_tool_loop` takes 19 parameters.
- Policy as code: 76 `requires_confirmation` + 56 `untrusted_output`
  impls vs a 62-entry `AGENT_DESCRIPTORS` metadata table.
- Mega-files mixing prod and tests (`github/mod.rs` 2,544 LOC 75%
  tests, `permission.rs` 1,771, `config_file.rs` 2,394, …).
- Perf: the whisper "worker pool" is one `Arc<Mutex<WhisperState>>`
  shared by up to 8 workers (`stt-core`) — inference is fully
  serialized and 7 workers are idle memory; default should be 1.
- Dead code: `UserContext::was_invoked`/`record_invocation`,
  `_unused_imports` hack, 28 `#[allow(dead_code)]`; doc drift
  ("ten crates" vs eleven).

### 2.3 Axis-2 roadmap

Quick wins (days, behavior-preserving): macros for the `FromRef`
newtypes and cfg-pair routers (~350 LOC); dead-code removal + gitignore/
doc hygiene; shared `egress_config_for`; move inline test modules out of
the 6 mega-files; `setup_espeak_data_dir` → `nagent-tts`; frontend
phase-0 foundations (`deno.json`/`deno.lock`, `vendor/MANIFEST.json` +
check script, `ui:check/lint/fmt/test` tasks + CI gate, `ui-budget.sh`).

Medium (weeks): config unification (drop `config/agents.rs` mirrors,
one generic env overlay — biggest single win, ~2k LOC, touches the 154
env vars so AGENTS.md §5 doc sync applies); shared
`nagent_support::rest` cached REST client + bounded `TtlMap` L1 for
github/shortcut (~500-800 LOC + memory bound); extract a `nagent-llm`
crate (pure move of `llm/`, ~8-9k LOC) + land `tests/layering.rs`;
`ToolLoopCtx` struct + pipeline decomposition of `chat_completions`;
confirmation policy as descriptor data (keep the trait for real
overrides like `email_send`); whisper worker default = 1 for the
shared-mutex backend; frontend: finish `window.__nagent*` removal,
adopt `useStatus` everywhere, lazy-load heavy vendor (vad/ort/katex/
highlight); slim voice image (make `whisper-rs-backend` optional);
resolve or delete the `db-sqlite`/`db-postgres` marker features.

Big bets (quarter-scale): TS migration phases per
`1796633920624-frontend-vue-typescript.md` (esbuild via Deno, committed
output, CI freshness gate — no Vite/SFC/vue-tsc); trust-zone split
(agent-runner binary for untrusted-input agents, no vault key); binary-
size program (`cargo bloat` baseline, vendor-out-of-embed decision,
`AGENTS=none` in slim images); optional sqlx compile-time macros +
`.sqlx` offline data.

Protect (do not regress): pure `nagent-agents` crate + capability
traits (`SecretSource`/`SecretSink`/`DocumentSource`); `Db::for_user`/
`admin` views; the single hardened egress client; per-agent cargo
features + `AGENTS=none|all`; descriptor registry + BM25 `search_tools`
with the search-loop hard block; the stateless voice-service split with
JWT + concurrency caps; on-request rate-limit sweep (no background
tasks); the `rust-embed` debug-from-disk/release-embedded serving
contract; the 23 server e2e test files as the routing/auth contract;
AGENTS.md §6 redaction everywhere.

Net effect of quick wins + medium: ~4-6k Rust LOC removed, 11.8k test
LOC relocated out of mega-files, bounded in-process caches, an honest
whisper worker count, compile-time-enforced layering — with the existing
1,400+ tests as the safety net.

## 3. Axis 3 — Autonomous daily assistant (PO)

### 3.1 Current state

Zero initiative today: no cron, webhook receiver, poller, or background
job framework; blueprint/task runs start only from a browser over SSE;
`PermissionStore` is chat-only and in-memory; the main server has no
WebSocket (no server→browser push; reports are pull-based or outbound
email). Strong primitives already exist: the blueprints engine + tasks +
persisted runs, the local_fs/local_exec sandbox, 20 read-only GitHub
tools + PR dashboard, the permission ladder with persistent
`tool_permissions`, memories, chat sessions/fork, hardened egress, and
email/CalDAV/Shortcut integrations.

### 3.2 Vision

A server-resident, per-user agent that runs on triggers and a clock:
(1) a daily digest (email + calendar + GitHub notifications/PRs +
Shortcut backlog → prioritized markdown into a dedicated chat session,
optionally emailed via the allowlisted `email_send`); (2) proactive
monitoring (GitHub webhook receiver for PR/CI/mention events, polling
monitors with persisted cursors as fallback); (3) an autonomous dev
loop (story/issue → plan → patch → `cargo fmt/clippy/test` → self-
review → report), stopping at human checkpoints for anything
irreversible.

### 3.3 Trust model and headless approvals

Ladder: L0 observe (no confirmation) → L1 propose (preview mode) →
L2 act with confirmation → L3 act autonomously within scoped grants.
For headless runs: any `NeedsConfirmation` call without a grant is
parked as a persisted `pending_approvals` row (badge on Tasks/Runs UI +
digest session), approvable later via the same sentinel machinery or
`POST /api/runs/:id/approve`. L3 grants become per-`(user, task,
tool, arg-pattern)` scope rows on `tool_permissions` (e.g. read-only
`github:*` on `owner/repo`, `local_exec` argv prefixes `cargo
test|clippy|fmt`). Writes (email send, calendar write, story create,
file write, future PR comment) are never L3; `email_send` stays pinned
always-ask. Hard ceilings regardless of grants: per-run wall clock,
per-user background-run slots, per-schedule min interval, egress
allowlists, sandbox roots, output caps, audit rows without secrets.
AGENTS.md §7 still wins absolutely: the agent never pushes and never
commits without an explicit in-session user instruction — the dev
loop's ceiling is a reviewed, tested, unpushed branch (+ draft PR once
a write tool lands).

### 3.4 Feature proposals

1. ~~`[scheduler]` subsystem + `schedules` table~~ — done: per-user
   cron-scheduled tasks (one schedule per task), `/api/schedules*` +
   `/api/tasks/:name/schedule*`, single boot supervisor claiming
   `next_run_at <= now`, headless `execute_run` (no SSE), Tasks-tab
   Schedule UI.
2. Webhook receiver `POST /api/webhooks/:source` (GitHub first): HMAC
   signature verification, body cap, per-IP limiter, enqueue-only with
   delivery-id dedupe; maps repo → owner via configured repos.
3. Polling monitors with persisted cursors (github notifications/PRs,
   inbox unread, calendar today) — nearly free thanks to the GitHub L2
   ETag cache.
4. Reference blueprints `daily-digest` and `pr-review` using new input
   nodes (`input.email_inbox`, `input.caldav_today`,
   `input.github_notifications`, `input.shortcut_backlog`) following
   the `input.github_pr` pattern, plus `output.chat_session` and
   `output.email` nodes.
5. Blueprints v2 `tool.<agent>` nodes (already reserved in
   `docs/blueprints.md`) so a graph can call `local_exec`/`github_*`/
   `local_read_file` mid-run with per-node confirmation; add a sandboxed
   fenced `local_write_file` for the edit step.
6. Autonomous dev loop v1 (`issue-to-pr`): story/issue → plan → patch →
   `local_exec cargo fmt/clippy/test` → self-review → report to a chat
   session (+ Shortcut comment once `shortcut_add_comment` is
   registered) → stop; the human commits/pushes.
7. Report channels: dedicated chat session per run, digest email,
   dashboard badges, a cross-blueprint Runs view; live push later
   (server has no WS today).

### 3.5 New risks autonomy adds (mitigations)

Prompt injection at scale (PR diffs/emails/issues read headless — fence
all inputs and webhook payloads, never let injected text reach an
unattended approval); headless approval bypass (persisted scoped
grants, honor `allow_permanent_override` opt-outs); webhook endpoint
abuse (HMAC + caps + limiter + enqueue-only); resource exhaustion
(slots, min interval, wall clock, LLM-node cap per run); egress via
`web_fetch` in L3 (host allowlist mandatory, default deny); secrets in
child env (reuse the `local_exec` scrubbed env); cross-user (everything
scoped via `for_user`, webhooks resolve repo→owner from the owner's
config).

### 3.6 Axis-3 roadmap

Now: report channels (`output.chat_session`, digest email — the Runs
view already badges `source`); headless permission resolution (scoped
grants + `pending_approvals` — table landed in migration 0023, the
approve/deny routes land with blueprints v2); reference blueprints
`daily-digest` / `pr-review`. ~~Scheduler core~~ done (schedules on
tasks, supervisor, headless runs, Tasks UI).
Next: GitHub webhook receiver (+ CI-log gap G2 from plan
1796022909851); blueprints v2 `tool.*` nodes + `local_write_file`;
dev loop v1; skills integration (plan 1796053196518) as the per-user
runbook layer. Later: polling monitors; GitHub write tools
(create PR/issue comment — scope-limited, confirm-on-write, never L3,
never push); server→browser push; shared/cross-user blueprints (v1
non-goal); schedules in settings export.

## 4. Axis 4 — The product's developer experience: nagent as an autonomous dev tool on the user's projects

Reworked 2026-12-07. The first draft of this axis covered the DX of the
nagent *repo itself* (Makefile targets, CI gates, devcontainer,
`docs/development.md`); those are repo-hygiene items and now live under
Axis 2 — see §8 rows P0-1, P0-2, P1-5, P2-4 (relabeled "repo DX").
This axis is about the **product**: what nagent is missing to develop
autonomously on the *user's* own codebases.

### 4.1 What exists today (product side)

- `local_fs` sandbox on operator-configured `allowed_roots` — the user
  points it at their own checkout: `local_list_files` /
  `local_read_file`, 4-layer fail-closed confinement (canonical-root
  match, lexical `..`/absolute refusal, symlink-component refusal,
  canonicalise + `starts_with`), byte/file caps, binary skip list,
  confirm-on-read, untrusted fence. **Read-only: no write/edit tool.**
- `local_exec` (feature `local-exec-agent`, default OFF): one
  allowlisted argv per call, no shell, default commands
  `cargo, make, git, rg, tail`; `git` restricted to read-only verbs
  with dangerous flags denied (`-c`/`--git-dir`/`--exec`/…); cwd
  confined to the same roots; scrubbed child env; per-call timeout
  (60 s) + 64 KiB output caps; `redact_argv` per AGENTS.md §6;
  confirm-per-call with session override.
- GitHub: 20 read-only agents incl. `github_get_pr_diff` /
  `github_get_pr_files` / `github_list_pr_reviews` /
  `github_list_pr_comments` / `github_get_repo_tree` /
  `github_search_code`, multi-account fan-out, two-tier cache with
  ETag revalidation, per-account rate-limit short-circuit; pure-API
  PR dashboard. **No write tools by design.**
- Blueprints: `input.github_pr` (modes detail|diff|files|commits|
  comments|reviews|ci), `input.shortcut_story`, `input.text`,
  `llm.prompt`, `output.text`; tasks + persisted runs + SSE — the
  "PR review" flow already has a blueprint shape. No `tool.*` nodes
  yet (reserved for v2 in `docs/blueprints.md`).
- Permission ladder L0–L3 with persistent `tool_permissions`, per-call
  approval cards, `preview: true` write previews
  (`shortcut_create_story`), memories, skills plan (1796053196518).

### 4.2 What is missing for autonomous development on user projects (ranked)

- **P0**
  1. `local_write_file` / `local_edit_file` agents reusing
     `FsSandbox` (same 4-layer validation, size caps, confirm-on-write,
     untrusted fence): without a sandboxed write the agent can read a
     checkout but never fix anything.
  2. `local_exec` dev-loop ergonomics: extend `allowed_commands` with
     the project toolchains users actually need (`deno`, `npm`/`pnpm`
     when a JS project is in scope), a documented long-build profile
     (`LOCAL_EXEC_TIMEOUT_MS=600000`,
     `LOCAL_EXEC_MAX_OUTPUT_BYTES=262144`) since a full
     `cargo test --workspace` exceeds the 60 s / 64 KiB defaults, and
     a **scoped git-write policy**: branch/commit verbs only under an
     explicit per-`(user, root, task)` grant; `push` never (AGENTS.md
     §7 — the human pushes).
  3. CI observability for the loop: plan 1796022909851 gap G2 —
     `github_list_workflow_runs` / `github_get_job_log`
     (`actions:read` scope) so the agent can read its own CI failures.
- **P1**
  4. Blueprints v2 `tool.<agent>` nodes so the dev loop is a
     declarative, auditable graph (issue → plan → patch → test →
     review → report) instead of an ad-hoc chat; ship the reference
     blueprints `pr-review` and `issue-to-pr`.
  5. GitHub write tools, scope-limited, confirm-on-write, never L3:
     `github_create_pr` (draft), `github_add_pr_comment`,
     `github_create_issue_comment`, `github_create_issue`.
  6. Skills (plan 1796053196518) as per-user runbooks the dev-loop
     blueprints load: review rubric, commit conventions, test
     strategy.
- **P2**
  7. Webhook receiver for the user's repos (HMAC-verified
     `POST /api/webhooks/github`) turning PR / CI / mention events
     into runs — event-driven review instead of polling.
  8. Polling monitors with persisted cursors (PRs awaiting review, CI
     failures, notifications delta) — nearly free thanks to the L2 ETag
     cache.

### 4.3 Relation to Axis 3

Axis 3 is nagent as a daily autonomous assistant (digest, monitoring);
Axis 4 is the dev-work slice of it. The sandbox capabilities (4.2
P0-1/P0-2), the graph form (4.2 P1-4) and the human checkpoints
(commit/push stay with the user, AGENTS.md §7) are exactly what the
Axis-3 dev loop v1 (§3.4 item 6) needs — build them together.

## 5. Merged sequencing

| Phase | Axis 1 (product/UX) | Axis 2 (architecture + repo DX) | Axis 3 (autonomy) | Axis 4 (product dev-exp) |
| --- | --- | --- | --- | --- |
| **0 — hygiene (done 2026-12-07)** | N1 English/i18n sweep, N2 doc sync — done | Quick wins — done: macros, dead code, tests relocation, egress helper, espeak dedup; remaining: repo DX (Makefile dev-loop targets, `rust-toolchain.toml`, devcontainer, `docs/development.md`, `.env.example`, `examples/dev-self.toml`), CI gates (deno verify, layering test, all-agents tests) | — | — |
| **1 — foundations + first automation** | N3 command palette, N4 partial transcripts, N5 single approval surface, N6 toasts, N7 welcome, N8 mobile | Config unification, shared REST client + bounded L1, `nagent-llm` extract, whisper worker = 1, slim voice image | ~~Scheduler core~~ done (schedules on tasks, migration 0023, supervisor, Tasks UI); remaining: headless scoped approvals, `daily-digest` + `pr-review` blueprints, Runs view | Sandboxed `local_write_file`/`local_edit_file`, `local_exec` dev-loop profile (toolchain allowlist, long-build, scoped git-write grants), CI-log tools (gap G2) |
| **2 — product + autonomous dev loop** | X1–X3, X8, X9 | `ToolLoopCtx`, descriptor-driven confirmation policy, frontend globals removal + lazy vendor, nextest, test map | GitHub webhooks, blueprints v2 `tool.*`, dev loop v1, skills | Reference dev-loop blueprints (`pr-review`, `issue-to-pr`), skills runbooks, scoped GitHub write tools (draft PR / comment) |
| **3 — scale** | X4 dashboards (mail/calendar/X), X5 memory browser, X6 documents tab, X7 task scheduling UI | TS migration phases | Polling monitors, server→browser push | Webhooks on user repos, cross-project monitors |
| **4 — big bets** | L1 activity center, L3 blueprint gallery, L4 vision, L5 PWA | Trust-zone split, binary-size program, sqlx macros | Cross-user sharing | — |

Dependencies: Axis-2 phase 0/1 (layering test, deno gate, config
unification) should land before heavy Axis-1 UI work so new UI rides a
typed, CI-gated frontend; Axis-3 phase 2 depends only on existing
blueprints + permissions; X7 (task scheduling UI) is the front end of
the Axis-3 scheduler and should be built on it, not beside it; plan
1791234616248 B1 (reminders) should be built on the scheduler supervisor.
The product harness (§9) rides the autonomy phases: H6/H7 with phase 1
(P0-3 scheduler + headless approvals), H1–H4 in phase 2 (with P0-4
sandboxed write and the Axis-4 dev loop), H5/H8–H10 in phases 2–3.

## 6. Invariants (never regress)

- AGENTS.md §6: no credential ever in an error path, log, UI, or audit
  row; `redact_command`/`redact_argv` pattern mandatory for new wire
  clients; `echo_on_edit = false` for secret fields.
- AGENTS.md §7: the agent never pushes; commits only on explicit
  in-session user instruction — including for autonomous runs.
- Fail-closed allowlists everywhere: egress SSRF pre-flight, per-
  integration host allowlists, local_fs roots, email recipient
  allowlist, MCP host allowlists.
- Untrusted-input fences on all external content fed to the LLM,
  including webhook payloads and PR diffs in blueprint templates.
- Per-user scoping of every table/route/agent call; audit rows carry
  names/statuses/outcomes only.
- Voice service stays stateless, JWT-gated, concurrency-capped.
- Zero-warning build; `cargo fmt`, `clippy`, `audit` clean (AGENTS.md §2).
- English-only content (§1); documentation synced in the same commit
  for any build/runtime/config change (§5).
- Existing e2e/integration tests are the contract: `round_halts.rs`,
  `tool_permissions_e2e.rs`, the voice-service integration suite must
  stay green through every refactor.

## 7. Open decisions for the operator

1. ~~Phase ordering: Axis-1 quick UX wins first, or Axis-3 scheduler
   first?~~ answered: the scheduler core landed first (it depended on
   nothing new); Axis-1 quick wins are next.
2. TS migration timing relative to new panels (X2/X4/X6) — migrate the
   pilot first so new panels are born in TS?
3. PWA (L5) and vendor-out-of-embed need operator sign-off (plan
   1791234616248 / restructure package H).
4. `db-sqlite`/`db-postgres` marker features: make them real cfg-gated
   drivers or delete them.
5. Trust-zone split (agent-runner binary) — deployment topology impact
   on `deploy/`; schedule after Axis-3 phase 3 proves the run model.
6. Cross-user/shared blueprints and schedules: explicitly out of v1
   scope; revisit in phase 4.
7. Harness merge policy (§9): PRs the harness opens on the user's repo
   are always draft and a human merges — confirm this stays
   hard-coded, no auto-merge?
8. Harness API shape (§9 H6): extend the existing
   `/api/blueprints/:name/run` + `/api/tasks` with async JSON results,
   or a dedicated `/api/harness/*` namespace?
9. Eval suite scope (§9 H9): fixture projects exercised only through
   the product API, or also in-repo bench tasks for nagent itself?

## 8. Productivity-ranked backlog (all four axes, re-ranked 2026-12-07)

Ranking criterion: weekly productivity gain — for the developer
working on nagent and for autonomous agent work done through nagent —
divided by effort. P0 = start now; each P0 item unblocks several
others. Item ids refer to the axis tables above (§1.3, §2.3, §3.6,
§4.2). Axis 4 was reworked 2026-12-07 to the product side; the former
repo-DX items are relabeled "2 (repo DX)".

| Rank | Item | Axis | Why it multiplies productivity | Effort |
| --- | --- | --- | --- | --- |
| P0-1 | Dev-loop Makefile targets (`check`, `run-dev`, `dev`, `watch`, `test-one`, `verify-js`) + `rust-toolchain.toml` + devcontainer + `docs/development.md` + `.env.example` + seed `examples/dev-self.toml` | 2 (repo DX) | Removes the per-iteration tax (release link cost, unknown commands, no seed config) on every future change to the repo | S–M |
| P0-2 | CI gates: Deno `verify-*.ts`, `nagent-agents` layering test, `all-agents,local-exec-agent,shortcut-agent` test job | 2 (repo DX) | Makes refactors safe to merge; protects every other item below | S |
| P0-3 | ~~Scheduler core~~ done — schedules on tasks (migration 0023), supervisor, headless runs, `/api/schedules*`, Tasks Schedule UI. Remaining: headless scoped approvals (`pending_approvals` table ready) + `daily-digest` / `pr-review` reference blueprints + Runs view polish | 3 | Flagship daily-productivity feature: automates inbox/PR triage and review on a clock; the core landed, the rest rides it | M–L |
| P0-4 | Sandboxed `local_write_file` / `local_edit_file` + `local_exec` ergonomics (`deno` allowlisted, long-build profile documented) | 4/3 | Turns nagent from read-only into able to edit and verify code on this repo — prerequisite of the autonomous dev loop (P2-2) | M |
| P1-1 | Config unification (drop `config/agents.rs` mirrors; biggest single win ~2k LOC; AGENTS.md §5 doc sync over the 154 env vars) | 2 | Fewer files to touch whenever an agent or config knob is added | M |
| P1-2 | N3 command palette, N4 partial transcripts, N5 single approval surface, N6 toasts, N7 welcome home | 1 | Daily leverage in the chat, the main surface | S–M |
| P1-3 | GitHub webhook receiver + CI-log tools (plan 1796022909851 gap G2) | 3 | Event-driven review/CI monitoring, complements the scheduler | M |
| P1-4 | Shared `nagent_support::rest` client + bounded `TtlMap` L1, `nagent-llm` extract, `ToolLoopCtx`, whisper worker = 1, slim voice image | 2 | Memory/CPU/build-time wins and cleaner seams for everything after | M |
| P1-5 | Observability in the quick start (`RUST_LOG`, `LLM_TOOL_DEBUG_LOG_PATH`, `make logs`) | 2 (repo DX) | Debugging agent behavior stops being guesswork | S |
| P2-1 | X1–X3, X8, X9 (session search, agent catalog panel, PR detail drawer, retry sentinel/citations, per-session model) | 1 | Depth in the main panels | M |
| P2-2 | Blueprints v2 `tool.*` nodes + sandboxed write in graphs + dev loop v1 (`issue-to-pr`, human commits per AGENTS.md §7) + skills runbooks | 3 | The full autonomous dev loop, behind human checkpoints | L |
| P2-3 | Frontend globals removal, `useStatus` adoption, lazy vendor loading, descriptor-driven confirmation policy | 1/2 | Smaller transfers, reviewable security policy | M |
| P2-4 | Repo-DX hygiene: `home/` stray, per-worktree `CARGO_TARGET_DIR` note, nextest, test map | 2 (repo DX) | Compounding polish | S–M |
| P3-1 | X4–X7, L1–L7 (mail/calendar/X dashboards, memory browser, documents tab, task-scheduling UI, activity center, skills UI, PWA, HA/translate) | 1 | Breadth once the core loop is solid | M each |
| P3-2 | Axis-2 big bets: TS migration, trust-zone split, binary-size program, sqlx compile-time macros | 2 | Quarter-scale maintainability and security; P0-2 gates are their prerequisite | L |
| P3-3 | Polling monitors, GitHub write tools (never L3, never push), server→browser push, cross-user sharing | 3 | Scale of autonomy beyond the daily loop | M–L |

Note: the Axis-2 big bets sit in P3 not because they are low value but
because they pay off at quarter scale and carry migration risk; the
P0-2 CI/layering gates must land first.

## 9. AI dev harness — a product feature (added 2026-12-07, reworked same day to product-only)

Confirmed scope: the harness is **what nagent ships**, not how nagent
itself gets built. It lets an AI — nagent's own agents, or any
external agent through the API — drive development on the **user's
projects** end-to-end and verifiably: task in → isolated run against
the user's checkout → patch + machine-checked results → draft PR on
the user's repo → human review → merge. The repo-internal tooling
(Makefile targets, deno CI gate, devcontainer, worktree script) that
we need to build and iterate on nagent itself stays repo DX — §8
P0-1/P0-2 — and is deliberately not part of this section.

### 9.1 Components

| # | Component | What it is | Why the harness needs it | Effort | Builds on |
| --- | --- | --- | --- | --- | --- |
| H1 | Structured feedback contract | every agent/run result is machine-parseable, never prose-only: `local_exec` already returns a `{command (redacted), exit_code, stdout/stderr capped}` envelope; extend run events to a JSON form (`GET /api/runs/:id/events?format=json`) with `file:line` extraction from compiler output | an external agent loops on structure, not on parsing chat text | S–M | `local_exec` result envelope, run SSE events |
| H2 | Project map of the user's repo | on first run against an `allowed_roots` entry, build + cache a project map (tree summary; detected build/test/lint commands from Makefile / Cargo.toml / package.json / deno.json; entry points; test map) via `local_list_files` / `local_read_file`; refresh on demand | agent onboarding on the user's project in seconds instead of hours | M | local_fs, §4.2 P0-1 |
| H3 | Run isolation | each headless run executes against an isolated view of the allowed root — server-side `git worktree`/branch or snapshot copy — never the user's live checkout; the resulting diff is the run artifact | the user's working tree is never touched by an autonomous run | M | local_fs sandbox, scoped git-write grants (§4.2 P0-2) |
| H4 | The user's CI as the gate | the harness treats the project's own checks as the gate: run them via `local_exec` (commands detected by H2) and/or read CI status via GitHub (gap G2: workflow runs + job logs); a run is "green" only when they pass, and the report links the CI run | "green" must mean the project's own definition of green | M | §4.2 P0-3 (G2), H1 |
| H5 | Task intake → draft PR loop | issue / story / label on the user's repo → harness run → **draft** PR on the user's repo with a structured report: files changed, commands + exit codes, tests/CI status, approvals consumed, remaining risks | the unit of agent work must be reviewable in one place | M | Axis-3 webhooks, Axis-4 GitHub write tools (§4.2 P1-5) |
| H6 | Run / report API | async headless runs with machine-readable results: `POST /api/tasks/:name/run?async=1` → run id; `GET /api/runs/:id` (status, JSON events, artifacts: diff + test output); `POST /api/runs/:id/approve`; outbound webhook | external agents need a programmatic contract, not a browser | M | P0-3 scheduler, §3.3 headless approvals |
| H7 | Approval & safety rails for headless runs | persisted scoped grants + `pending_approvals` + approve/deny endpoint; writes never L3; `push` never; sandbox roots, egress allowlists, redaction (incl. run artifacts), per-run caps, audit rows | autonomy without a human in the loop must fail closed | M | §3.3, §6 invariants |
| H8 | Run observability | run id on every log line, `/metrics` (gap G3), tool debug log, run trace linked to the CI result and the PR | "why did the agent do X" must be answerable after the fact | S–M | P1-5 |
| H9 | Eval / benchmark suite | fixture projects + task definitions (`harness/bench/*.json` in the repo for development; product-side: run them through the API) with expected checks; metrics: pass rate, time-to-green, revert rate, cost per task | without eval, "the harness works" stays anecdotal | M–L | H1, H5, H6 |
| H10 | Human checkpoint UI in nagent | Runs view: run list, status, diff preview, test output, approve/deny with reason, "apply to my worktree"; PR review integration | the user stays the reviewer — review must be one click | M | P0-3 Runs view, X3 PR drawer |

### 9.2 Harness backlog (ranked)

| Rank | Item | Why now |
| --- | --- | --- |
| H-P0-1 | H6 + H7: headless run API (async + JSON events + artifacts) and the approve/deny endpoint with scoped grants | the product-side contract every external agent needs; unblocks everything else |
| H-P0-2 | H1 + H2: structured feedback (JSON run events, `file:line` extraction) + cached project map per allowed root | makes agent loops on user projects deterministic |
| H-P0-3 | H3 + H4: run isolation (worktree/snapshot) + user-CI gate (local checks + gap-G2 CI tools) | safety + "green" before anything lands |
| H-P1-1 | H5: intake → draft-PR loop with structured report on the user's repo | first end-to-end agent PR through the product |
| H-P1-2 | H8: run observability (run ids, `/metrics`, debug log, CI link) | debuggability of agent behavior |
| H-P2-1 | H9: eval suite through the product API + metrics | measures whether the harness improves over time |
| H-P2-2 | H10: checkpoint UI polish (diff preview, one-click approve) | review ergonomics |

### 9.3 Hard rules for the harness (non-goals)

- PRs the harness opens on the user's repo are always **draft**; a
  human merges. The harness never pushes (AGENTS.md §7).
- No credential in clear anywhere — including run artifacts: diffs,
  logs and reports are scrubbed per §6 before leaving the sandbox.
- Every headless run is bounded (wall clock, per-user slots, output
  caps) and audited; runs execute on isolated copies, never the live
  checkout.
- Eval fixtures contain no real credentials or private data.

### 9.4 Mapping to the phases (§5)

The product harness rides the autonomy phases: H6/H7 with phase 1
(P0-3 scheduler + headless approvals); H1–H4 in phase 2 (with P0-4
sandboxed write and the Axis-4 dev loop); H5, H8–H10 in phases 2–3.
