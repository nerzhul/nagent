# Plan — P2-3 PM2 session digests + X5 memory browser

> Status: proposed 2026-12-18 against HEAD `542b21c`. Backlog item
> **P2-3**, consolidated plan §2.2 and §9.2 item 5. The recommendations
> in §3 are the defaults used by the phases below; the operator decisions
> that can still change them are collected in §10.
>
> Goal: turn project memory into a browsable, editable cross-session
> handoff mechanism without weakening the existing encryption, per-user
> isolation, approval, or prompt-injection boundaries.

## 1. Scope

In scope:

- Project session digests stored as `project_memories.kind = "digest"`
  with `source_session_id`, produced at compaction and archive, plus an
  explicit on-demand summarize/regenerate action.
- One automatic digest per `(user, project, source session)`, with
  idempotent refreshes instead of append-only duplicates.
- An X5 Settings → Memory browser with **Personal** and **Projects**
  tabs: metadata list, bounded search, on-demand plaintext detail,
  edit/re-tag, and forget for both memory families.
- Cross-session handoff of the latest digest into a new empty session on
  the same project, with an explicit UI action and bounded prompt
  injection.
- Confidence decay for project memories through the existing PM3
  consolidation supervisor.
- Optional read-only Markdown export of one project's memories as a
  browser download. The DB remains the store of record.

Out of scope:

- PM3 reflection/adjudication over digests (P2-9); this plan only
  unblocks it.
- A personal/non-project digest store. The consolidated `kind = digest`
  contract maps to `project_memories`; `memories` has no `kind` column.
- Map-reduce summarization of arbitrarily large sessions, automatic
  archive policy, memory import through Settings export, cross-user
  sharing, and `.nagent/memory.md` as a primary or synchronised store.
- New agent-invoke HTTP routes, new runtime configuration knobs, remote
  Git operations, or changes to the existing session-fork semantics.

## 2. Verified current state (2026-12-18)

| Area | What exists | Gap relevant to P2-3 |
| --- | --- | --- |
| Project schema | Migration `0037_project_memories.up.sql` already provides encrypted `content`, `kind` including `digest`, `source_session_id`, `confidence`, `last_used_at`, and `expires_at`. | No automatic digest producer, browser update path, cross-project browser queries, or digest uniqueness. |
| Personal schema | Migration `0010_memories.up.sql` provides encrypted `value`/`notes`, plaintext taxonomy, `source_kind` (`user_stated` / `llm_inferred`), and `source_session_id`. | No `digest` kind and no update path; personal search cannot SQL-scan encrypted values. |
| PM1 agents | `project_memory_store`, `project_recall`, and `project_memory_forget` exist in `crates/nagent-agents/src/agents/project_memory.rs`; the store already accepts `kind = "digest"` and stamps the current session. | Manually written digest rows are possible today, so a new uniqueness rule must not invalidate them. |
| Prompt injection | `llm/proxy/sandbox.rs:238-266` recalls with `kind = None`; `llm/prompt.rs:119` renders one flattened, approximately 4 KiB `<project_memory>` block. | Once digests exist, they can crowd out facts/gotchas and be re-injected into their own source session. |
| Compaction | Proactive, reactive-after-400, and pre-send funnels in `llm/tool_loop.rs` all call `llm/compaction.rs::persist_compaction`; migration `0042` stores the latest summary and `covered_through`. | No funnel writes a project digest. `ToolLoopCtx` already carries `user_id`, `chat_session_id`, `project_memory_source`, and `project_key`. |
| Archive/manual | `chat/sessions.rs::archive_handler` only changes the archive flag. `summarize_history` is private to `llm/tool_loop.rs`; the existing compact route only flags a future compaction. | No archive digest and no on-demand digest-producing summarize route or tool. |
| Personal HTTP/UI | `memories/routes.rs` has `GET /api/memories` (64 metadata rows) and `DELETE /api/memories/{id}`. `static/chat/location.js` renders that list in Settings → Privacy. | No plaintext detail, search, edit/re-tag, or HTTP tests. Plaintext is deliberately absent from current list responses. |
| Project HTTP/UI | `project_memories/` contains only `adapter.rs`, `identity.rs`, and `mod.rs`; the DB repository has `store`/`recall`/`forget`. | No project routes, projects tab, browser update, export, or cross-user route tests. |
| Decay | `consolidation/mod.rs` decays personal memories every configured pass (factor 0.9, floor 0.05, seven-day cutoff), behind opt-in `[consolidation]`. | Project memories are untouched; digest reflection remains explicitly deferred. |
| Handoff | Session fork copies a raw message prefix; both memory tables retain `source_session_id` without a session FK. | No digest-based handoff and no defined deletion/retention UX. |

## 3. Recommended product contract

### 3.1 Digest ownership and lifecycle

- **Project-scoped only.** A digest requires a resolved `project_key`.
  Sandbox-less sessions keep their existing `chat_compactions` behavior
  and never write an anonymous project row. The manual endpoint returns
  an actionable 409 asking the user to attach a project sandbox; the
  automatic archive path skips digest creation without blocking archive.
- **Two origins.** `origin = "automatic"` identifies rows written by the
  digest service (compaction, archive, or the summarize endpoint).
  `origin = "manual"` identifies rows written through the existing
  `project_memory_store` agent and rows subsequently edited by the user.
  Existing rows migrate as `manual`, so current manual `digest` entries
  remain valid and do not need destructive deduplication.
- **Compaction refreshes, it does not append.** After
  `persist_compaction` successfully returns a `covered_through` marker,
  the already-produced raw summary is encrypted and upserted as the
  automatic digest for that `(user, project, session)`. No second LLM
  call is needed. A failed digest write is best-effort and never fails
  the chat turn; no digest is written when compaction persistence could
  not establish an honest coverage marker.
- **Archive fills a missing digest.** A successful `archived = true`
  request calls an ensure-digest operation after the flag update. If a
  manual or automatic digest already exists, it does nothing. Otherwise
  it summarizes the persisted session and stores an automatic digest.
  Unarchive does nothing. Provider/DB failure is logged without content
  and does not roll back or fail the archive request; the manual action
  remains available for retry.
- **On-demand always means explicit refresh.** `POST
  /v1/chat/session/{sid}/digest` summarizes the owned session and
  upserts its automatic digest. It is a fixed server handler, not an
  agent-dispatch route. The existing `project_memory_store(kind =
  "digest")` remains available for LLM/user-authored manual digests.
- **Edits are not overwritten.** Editing an automatic digest changes its
  origin to `manual`; a later compaction may create a fresh automatic
  row but cannot overwrite the curated edit. Forgetting an automatic
  digest removes it; a later compaction or explicit regenerate can
  create a fresh digest, which the UI documentation must state.
- **Retention.** Digests outlive source-session deletion, matching the
  current non-FK `source_session_id` provenance and the goal of durable
  project learning. The browser marks the source session as unavailable
  instead of pretending it can still be opened.

### 3.2 Browser privacy contract

- List and search responses remain **metadata-only**. Plaintext
  `value`/`notes`/`content` is returned only by an explicit
  id-addressed detail request, never as a bulk list side effect.
- Search may decrypt a bounded candidate set server-side for BM25, but
  returns ids, taxonomy, rank, and timestamps only. The user opens a
  result to reveal its content.
- Detail requires the authenticated owner; every mutation also requires
  CSRF. Foreign or missing ids are indistinguishable 404s.
- Credential-like content is never re-displayed. Apply the existing
  project secret detector to project detail/edit/export and the same
  detector to personal detail/export: detail fails with a safe error and
  export substitutes `<redacted>`; Forget remains available. Errors and
  audit rows never contain the matched value or memory plaintext.
- Management routes remain usable when automatic memory injection is
  disabled, so a user can still inspect and delete existing data.
  Automatic digest creation and injection honor both `memory_enabled`
  and `LLM_ALLOW_USER_MEMORY`; a missing vault key disables plaintext
  detail/edit/export with a clear 503.

### 3.3 Cross-session handoff

- Regular `<project_memory>` injection excludes `kind = "digest"`.
- A new **empty** session attached to a project may receive at most one
  latest digest whose `source_session_id` differs from the current
  session, in a separate fenced `<project_session_digest>` block.
  Existing non-empty sessions do not repeatedly receive old digests.
- The digest and fact blocks share one bounded context budget
  (approximately 4 KiB total), with the digest rendered as structured
  Markdown rather than flattened into one bullet. Memory remains context,
  not instructions; digest content stays behind the untrusted-input fence.
- The digest detail UI offers **Start handoff session**. It uses the
  existing session-mint and sandbox-attach APIs, then switches to the
  new empty session. It does not copy messages, checkpoints, or the
  source worktree. The first turn performs the bounded injection above.

## 4. Data model — migration `0050_pm2_digests_memory_browser`

Add paired up/down migrations; latest existing pair is `0049`.

| Change | Reason |
| --- | --- |
| `project_memories.origin TEXT NOT NULL DEFAULT 'manual'` | Separates service-generated digests from existing manual `digest` rows without rewriting or deleting user data. Validate `manual` / `automatic` in Rust. |
| `project_memories.updated_at TEXT NULL` and `memories.updated_at TEXT NULL` | Supports digest refresh times, browser display, and optimistic edit concurrency. Reads expose `revision = COALESCE(updated_at, created_at)` as an opaque token returned verbatim by the API. |
| Partial unique index on `project_memories(user_id, project_key, source_session_id)` where `kind = 'digest' AND origin = 'automatic' AND source_session_id IS NOT NULL` | Guarantees one refreshable automatic digest per user/project/session on both SQLite and Postgres, including concurrent compaction requests. Manual digests are intentionally outside the index. |
| Browser index on `project_memories(user_id, created_at DESC)` | Supports bounded cross-project list queries; existing `(user_id, project_key)` remains the recall index. |

Repository work in `nagent-db/src/types.rs`, `memories.rs`, and
`project_memories.rs`, for **both** SQLite and Postgres:

- Personal: id-addressed ciphertext read, metadata search/list with
  deterministic pagination, update with revision check, and existing
  decay methods reused unchanged.
- Project: `upsert_automatic_digest`, id-addressed read/update/forget,
  cross-project metadata list, project-summary list, bounded search
  candidates, latest-digest lookup excluding a session, non-digest
  injection recall, and `decay_stale`.
- Automatic upsert preserves `id` and `created_at`, replaces ciphertext
  and confidence, and sets `updated_at`. Browser update sets
  `updated_at`; editing an automatic digest also sets `origin =
  'manual'`. `project_key`, `source_session_id`, and personal provenance
  are immutable through the browser API.
- Updates use `WHERE user_id = … AND id = … AND COALESCE(updated_at,
  created_at) = …`; a stale revision affects zero rows and maps to 409.
  The client returns the opaque revision unchanged, without reformatting
  timestamps, avoiding both false conflicts and silent last-write-wins
  data loss across two open tabs.

No new table is needed for digests and no config knob is proposed.

## 5. Backend implementation

### 5.1 Shared digest service

Add `crates/nagent-server/src/session_digests/` with a narrow server-side
writer port and a service built from the existing DB, vault key, project
memory adapter, chat stores, sandbox resolver, and LLM state.

- Extract `summarize_history` from `llm/tool_loop.rs` into a shared
  `llm/summarize.rs` without changing current compaction behavior. Add a
  digest prompt requesting goals, decisions, project facts/gotchas, open
  questions, and next steps; reuse the existing provider adapter,
  non-streaming response normalizer, timeout, and token caps.
- Extract session project-key resolution from `llm/proxy/sandbox.rs`
  into a helper shared by chat, archive, and the manual endpoint. It
  must use the persisted session sandbox/worktree binding and the same
  ownership checks; never accept a filesystem path or `project_key`
  from the browser.
- Build manual/archive input from the per-user store replay and the
  latest compaction summary plus uncovered tail. Record the actual
  covered-through ordinal in the encrypted digest header. If honest
  bounded coverage cannot be computed, the manual route returns an
  actionable error and automatic archive skips; never label a truncated
  summary as a full-session digest.
- Thread a narrow `SessionDigestWriter` through `LlmState` /
  `ToolLoopCtx`, implemented by the server project-memory adapter. Do
  not add DB or vault-key dependencies to `nagent-agents` or
  `nagent-llm`; `tests/layering.rs` must remain green.

### 5.2 Compaction hook

Extend `persist_compaction` with an optional digest context rather than
adding three independent producer implementations. After its existing
compaction upsert succeeds:

1. Use the returned `covered_through` marker and raw summary (without
   the wire-only todo re-injection block).
2. Call the digest writer only when user, session, project key, memory
   opt-in, and writer are all present.
3. Upsert the automatic digest and write a content-free audit event.
4. Log only ids/counts/outcome on failure and return the original
   compaction result unchanged.

This single choke point covers proactive, reactive, pre-send, and the
one-shot compact request while preserving today's fail-open contract.

### 5.3 Archive and on-demand routes

- `PATCH /v1/chat/session/{sid}/archive`: retain the current response
  and CSRF/ownership behavior, then invoke ensure-digest best-effort
  when `archived = true`.
- `POST /v1/chat/session/{sid}/digest`: CSRF + `touch_and_verify`,
  resolve project, summarize, upsert, and return the digest detail.
  Return 404 for foreign/missing sessions, 409 when no project is
  attached or the session has no summarizable messages, and 503 when
  the required memory/LLM subsystem is unavailable. Its detail response
  follows the same credential-scan contract as the browser detail routes.
- Add **Summarize session** to the existing session action surface and
  **Regenerate** to digest detail; both call the same fixed route.

### 5.4 Browser service and HTTP surface

Build a small server-side `MemoryBrowserState` in `app.rs` from the same
DB and `CredentialsKey` as the existing adapters. Keep HTTP-only browser
operations out of the `nagent-agents` capability traits. Mount the
routers beside `mount_memories` in `http/mod.rs` under the existing
auth-protected subtree.

| Route | Contract |
| --- | --- |
| `GET /api/memories?q=&limit=&offset=` | Extend the existing personal metadata list with bounded taxonomy/value search and deterministic pagination; no plaintext. |
| `GET /api/memories/{id}` | Explicit personal detail with decrypted `value`/`notes`, metadata, and `revision`. |
| `PATCH /api/memories/{id}` | Edit subject/predicate/tags/value/notes/confidence with `expected_revision`; re-encrypt and preserve provenance. |
| `DELETE /api/memories/{id}` | Existing behavior retained. |
| `GET /api/project-memories/projects` | Per-user project summaries: key, safe display label, counts, latest revision; no content. |
| `GET /api/project-memories?project_key=&kind=&q=&limit=&offset=` | Metadata-only project entries with kind/digest filters and bounded BM25 search. |
| `GET /api/project-memories/{id}` | Explicit project detail with decrypted content, origin, source session, and `revision`. |
| `PATCH /api/project-memories/{id}` | Edit kind/content/confidence with `expected_revision`; re-encrypt and apply the automatic→manual rule. |
| `DELETE /api/project-memories/{id}` | Owner-scoped forget, indistinguishable 404, CSRF. |
| `GET /api/project-memories/export?project_key=&format=markdown` | Optional phase-5 Markdown attachment; read-only and content-scanned. |

Use hard caps for query length, page size, candidate decryption, detail
size, and export size. `path:` project keys get a basename display
label; full keys stay confined to owner-scoped API responses and never
appear in logs, audit rows, or prompt labels. Audit
kinds such as `memory_update`, `project_memory_update`,
`project_memory_digest_store`, and `project_memory_export` carry only
outcome/counts, never content.

### 5.5 Project confidence decay

Extend `consolidation::consolidate_user` and `PassReport` to call the new
project `decay_stale` with the existing factor/floor/cutoff. Keep LLM
adjudication personal-only. Digest handoff ordering uses
`revision`/`created_at`, not confidence, so decay never hides the latest
handoff; non-digest recall keeps its existing confidence ordering.

The supervisor remains opt-in under `[consolidation]`; this plan adds no
second schedule or new default-on background job.

## 6. Frontend implementation

- Add a **Memory** section to `static/settings-nav-view.js`,
  `static/index.html`, and the canonical i18n catalog. Keep the
  `memory_enabled` toggle in Settings → Privacy, but replace its small
  list with a link to the full browser.
- Move browser behavior out of `static/chat/location.js` into
  `static/settings-memory.js`; remove the old list rendering/fetch
  wiring so there is only one memory-list owner.
- **Personal tab:** search box, paginated metadata rows, tags /
  confidence / provenance, detail dialog, edit/re-tag form, and
  confirmed Forget.
- **Projects tab:** project selector, kind filter (including digest),
  search, metadata rows, detail/edit/forget, automatic/manual badge,
  source-session link or unavailable marker, Summarize/Regenerate,
  Start handoff session, and optional Export Markdown.
- Use the existing dialog, toast, confirm, CSRF, and session-switch
  patterns. Render memory text with `textContent` / the established
  sanitized Markdown path, never raw `innerHTML`. Abort stale search
  requests and handle 401/404/409/503 without echoing response bodies.
- Zero comments in JS/HTML/CSS. No new frontend framework or TS
  migration work is part of this plan.

## 7. Security and architecture invariants

- Every query and mutation is scoped by `user_id`; foreign sessions and
  memory ids remain indistinguishable 404s. CSRF covers every non-GET.
- No credential or memory plaintext in logs, error bodies, audit rows,
  toasts, or test snapshots. Credential-like detail is refused and
  export uses `<redacted>`.
- Digest generation honors the existing user opt-in and operator kill
  switch. Browser management remains available for data control.
- Digest and project-memory prompt content stays fenced as untrusted
  context; no digest instruction can authorize a tool or approval.
- No HTTP route dispatches an agent by name. Digest and browser routes
  are fixed server operations over owner-scoped stores.
- Archive remains non-destructive; handoff does not copy or share a
  worktree. No push/merge/revert behavior is introduced.
- SQLite and Postgres implementations stay behaviorally identical, and
  crate layering tests remain unchanged and green.

## 8. Phases and effort

| Phase | Content | Effort | Ship criterion |
| --- | --- | --- | --- |
| 1 | Migration `0050`, dual-engine repository methods, origin/revision types, automatic digest upsert, browser/decay groundwork and DB tests. No runtime behavior change. | S–M | Migration and repository parity tests pass, including existing manual digest rows and concurrent automatic upsert. |
| 2 | Shared digest service, compaction choke-point hook, archive ensure-digest, manual summarize route, and mock-upstream tests. | M | Compaction/archive/manual produce the contracted digest; opt-out/no-project/failure paths are harmless. |
| 3 | Browser state, personal/project routes, search/detail/edit/forget, new Settings Memory UI, and route/UI tests. | M | Both tabs satisfy the metadata-only/list versus explicit-detail contract and cross-user/CSRF/stale-edit tests. |
| 4 | Digest-aware injection budgets, empty-session handoff, UI handoff action, and project confidence decay. | S–M | A new session receives one other-session digest within budget; source sessions, opt-outs, and non-empty sessions do not. |
| 5 (optional) | Markdown download export, final docs cross-references, full regression pass. | S | Export is read-only, scanned, capped, and leaves the DB unchanged. Core P2-3 can ship without this phase. |

Total: **M**, at the upper end of the backlog S–M estimate. Phases 1–4
are independently reviewable; documentation for each phase lands in the
same commit as that phase.

## 9. Tests and documentation

### 9.1 Required test matrix

- **DB unit/parity:** migration up/down; manual digest coexistence;
  automatic upsert idempotency and concurrency; revision mismatch;
  deterministic pagination; latest-digest exclusion; non-digest recall;
  project decay cutoff/floor; cross-user isolation on every new method.
- **Digest service:** compaction success/failure marker; all three
  funnels share one producer; repeated compaction keeps one automatic
  id; archive creates only a missing digest; unarchive is inert; manual
  regenerate refreshes; no project/opt-in/key/LLM means no write;
  provider malformed/empty responses never store a digest; content and
  credentials never appear in logs/audit.
- **HTTP e2e:** add `tests/memories_e2e.rs`,
  `tests/project_memories_e2e.rs`, and digest coverage to the existing
  chat-session e2e suite. Cover list/search/detail/edit/forget, CSRF,
  foreign 404, stale-revision 409, kill-switch behavior, bounded caps,
  and the fact that list/search responses contain no plaintext.
- **Handoff e2e:** mock upstream + two sessions on one project prove
  latest-other-session injection, source-session exclusion, empty-session
  gating, shared byte budget, fencing, opt-out, and no worktree/message
  copying.
- **Frontend:** add `scripts/verify-memory-browser.ts` for tabs, search,
  detail/edit/forget, digest actions, handoff, and redaction states; run
  the existing chat-session/settings/static-asset verification scripts
  touched by the change.
- **Regression:** existing compaction, context rebuild, cross-user chat
  session, layering, memory/project-memory agent, consolidation, and
  static asset suites stay green.

Final local gates:

```text
cargo fmt --all -- --check
cargo build --workspace --all-targets
cargo build --workspace --all-targets --features all-agents
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features all-agents -- -D warnings
cargo test --workspace
cargo audit
deno test scripts/verify-memory-browser.ts
```

Run the Postgres parity suite with `NAGENT_TEST_PG_URL` (the existing CI
command is `cargo test -p nagent-db --lib -- --include-ignored`). All
builds must have zero warnings.

### 9.2 Documentation sync

- `docs/integrations/memory.md`: digest lifecycle/origins, new routes,
  explicit-detail privacy contract, search/edit behavior, decay,
  retention, handoff, and export.
- `docs/architecture.md`: memory/browser state and routes, the new
  digest service, compaction/archive hooks, injection split, project
  decay, and removal of the statement that PM2 is not implemented.
- `docs/ui_features.md`: Settings → Memory and session digest/handoff
  actions; update the old Privacy-list description.
- `docs/integrations/sandboxes.md`: only if session project resolution
  or attach/handoff behavior changes.
- `.kilo/plans/1797281405596-consolidated-global-plan.md`: link this
  dedicated plan from §2.2/P2-3 and §8; mark PM2 landed only after the
  acceptance criteria below are met.
- No README/config-example/env change is expected because no knob is
  proposed. If implementation introduces one, AGENTS.md §5 requires all
  configuration surfaces and parsing tests in the same commit.

## 10. Risks and operator decisions

| Decision / risk | Recommendation in this plan |
| --- | --- |
| Should non-project sessions have digests too? | **No in P2-3.** `kind = digest` belongs to `project_memories`; non-project sessions retain compaction summaries. A personal digest schema is a separate decision. |
| Does edit/reveal weaken the current no-plaintext HTTP posture? | Yes, deliberately and narrowly: explicit id-addressed detail only, owner + CSRF, credential scan, bounded search, content-free audit. Ratify before phase 3. |
| Should handoff injection be automatic or only button-driven? | Both use one mechanism: the button creates an empty attached session; only such new empty sessions auto-receive the latest other-session digest. Choose button-only if automatic injection is considered too surprising. |
| Should source-session deletion delete its digest? | **No.** Keep durable project learning and show the source as unavailable. Choose cascade deletion if provenance must always be resolvable. |
| Can archive wait for an LLM call? | No. Archive commits first and digest generation is best-effort; manual retry exposes failures. |
| Can automatic digests flood prompts or duplicate rows? | Separate kind budgets, one latest digest, empty-session gating, and the partial unique upsert index address both. |
| Can exports leak credentials or become a second store? | Scan/redact and cap a one-time download; never write `.nagent/memory.md` or treat the file as authoritative. |
| Is decay expected when consolidation is disabled? | Existing opt-in semantics stay unchanged; document that project decay runs only with `[consolidation].enabled = true`. |

## 11. Definition of done

- A project session can produce exactly one refreshable automatic
  digest at compaction, archive, or explicit request, with honest
  coverage and `source_session_id` provenance.
- Personal and project memories are searchable, inspectable, editable,
  and forgettable from Settings → Memory under the privacy contract.
- A new empty session can hand off the latest other-session digest
  without prompt flooding, source-session recursion, or worktree
  sharing.
- Project confidence decays through the existing consolidation job.
- Cross-user, CSRF, redaction, layering, SQLite/Postgres, frontend, and
  regression tests pass; docs match the shipped behavior.
- Optional export is either shipped with its tests/docs or explicitly
  deferred without blocking the core P2-3 acceptance criteria.
