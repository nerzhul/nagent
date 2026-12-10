# Async headless run API (H6) — `?async=1` trigger, persisted run events, JSON read endpoints, approve

Status: **plan, not started** (written 2026-12-21). Anchors verified
against HEAD `8aec18c`. Source: roadmap `1796658886857` §8 item
**P0-2** (H6 in §5): "async headless run API (JSON events + artifacts
+ approve) — parked-approval half already landed; the product-side
contract every external agent needs; unblocks H1/H5/H9". Open
decision §7 item 8 (extend the existing run routes vs a dedicated
`/api/harness/*`) is addressed in §4 below.

Goal: let any external agent (or the scheduler/webhooks) drive a
blueprint run over plain JSON HTTP instead of holding an SSE stream
open — start a run, get a run id, poll/read its events and artifacts,
and decide parked approvals — while the in-UI SSE path stays
byte-for-byte what it is today.

## 0. Measured today (why this plan exists)

- Runs are **SSE-only**: `POST /api/blueprints/:name/run`
  (`run_blueprint_handler`, `crates/nagent-server/src/blueprints/routes.rs:402`)
  and `POST /api/tasks/:name/run` (`run_task_handler`, `routes.rs:1285`)
  both end in `spawn_run` (`routes.rs:723`), which acquires a
  `run_slots` permit, calls `execute_run` and streams the returned
  `mpsc::Receiver` as `text/event-stream`. There is no async mode:
  `RunBody` is only `{ inputs }` (`routes.rs:351-354`).
- `execute_run` (`routes.rs:464`) persists the run row
  (`start_run`, `nagent-db/src/blueprints.rs:115`) and spawns the
  engine task with a `tokio::sync::mpsc::channel(64)`; the returned
  `RunHandle { run_id, events }` carries the receiver. **Headless
  callers drop the receiver** — the scheduler
  (`scheduler/supervisor.rs:167`) and the webhook path only keep the
  persisted row (`status`/`result`/`error`/`source`/`schedule_id` via
  `finish_run`, `blueprints.rs:126`). Events are lost for them.
- `RunEvent` (`crates/nagent-blueprints/src/runtime.rs:66`) already has
  the right shape — `RunStarted` / `NodeStarted` / `NodeOutput` /
  `NodeSkipped` / `NodeError` / `NodeAwaitingApproval` / `RunFinished` /
  `RunFailed` — and `run_event_to_sse` (`routes.rs:356`) maps it 1:1
  onto SSE frames for the editor's live run view. Nothing persists it.
- Parked approvals are landed: `pending_approvals` rows
  (`nagent-db/src/pending_approvals.rs`), decided through
  `GET /api/blueprints/:name/runs/:run_id/approvals` and
  `POST …/approvals/:approval_id` (`routes.rs:1366,1400`), with the
  in-memory wake channel (`blueprints/runtime.rs:39`). External
  agents currently have to know the blueprint name to reach these.
- Read side exists but is row-only: `GET …/runs`, `GET …/runs/:run_id`
  (`run_to_json`, `routes.rs:754`), `GET /api/tasks/runs`
  (`list_recent_runs_handler`, `routes.rs:817`). No events endpoint,
  no artifacts endpoint. `nagent-db/src/events.rs` is `auth_events`,
  unrelated.
- The scheduler's manual trigger already returns JSON
  (`{ run_id, source }`, `scheduler/routes.rs:398`) — the precedent
  for an async trigger response.

## 0.1 Existing seams (verified anchors at `8aec18c`)

| Concern | Anchor |
| --- | --- |
| Run routes | `blueprints/routes.rs:1448` `build_blueprints_router` — run/runs/approvals routes at `:1466-1490`; tasks at `:1480-1490` |
| SSE spawn | `spawn_run` `routes.rs:723`; `RunHandle` `routes.rs:452`; `execute_run` `routes.rs:464` (permit + row + spawned engine task + `tx.send` loop) |
| Event type | `nagent-blueprints/src/runtime.rs:66` `RunEvent`; SSE mapping `routes.rs:356` `run_event_to_sse` |
| Run row repo | `nagent-db/src/blueprints.rs:115` `start_run`, `:126` `finish_run`, `:140` `list_runs`, `:152` `list_recent_runs`, `:163` `get_run`, `:182` `prune_runs`; row JSON `run_to_json` `routes.rs:754` |
| Approvals | `nagent-db/src/pending_approvals.rs` (create/list/decide, both engines); handlers `routes.rs:1366,1400`; wake channel `blueprints/runtime.rs:39` |
| Headless callers | `scheduler/supervisor.rs:167` calls `execute_run` with `source="schedule"`; webhook drain still open (roadmap §3.3 item 1); manual schedule trigger JSON `scheduler/routes.rs:398` |
| Auth/CSRF pattern | every handler: `AxumExtension(user)` + `check_csrf(&headers, &user)` + `store.for_user(user.id)`; cross-user → 404 |
| Migrations | at HEAD: latest pair `0026_skills`; `0027` is taken by `0027_blueprint_runs_sandbox` (P1-4 phase 1, shipped 2026-12-21) — this plan's migration is `0028_run_events`; renumber at implementation time if another migration lands first |
| Run slots | interactive `run_slots` semaphore in `spawn_run`; background slots for scheduler/webhooks (see `execute_run` doc comment, `routes.rs:~460`) |

## 1. Phase 1 — persist run events (dual-write, SSE unchanged)

1. New migration `0028_run_events`: table
   `run_events (id, run_id, user_id, seq INTEGER, ts, event TEXT)` with
   an index on `(run_id, seq)`, plus `run_artifacts (id, run_id,
   user_id, name, kind, content_type, size, body BLOB/TEXT, created_at)`.
   Both engines (sqlite + postgres modules), following the
   `pending_approvals.rs` pair pattern. `user_id` on both tables so
   every read is `for_user`-scoped without a join.
2. In the spawned engine task inside `execute_run` (where `tx.send`
   happens today), also append each `RunEvent` to `run_events` with a
   monotonically increasing `seq` (an `AtomicU64` per run), capped:
   `max_events_per_run` (config, default e.g. 5000) and per-event
   byte cap (`max_node_output_bytes` already bounds `NodeOutput`).
   Persistence failure is logged + audited, never fails the run —
   the SSE channel stays the live path.
3. `prune_runs` (`blueprints.rs:182`) also deletes the run's events +
   artifacts; run deletion (`delete_run_handler`, `routes.rs:859`)
   cascades the same way.
4. Artifacts v1: at `finish_run` time, store the run `result` JSON
   and `error` as artifacts `result.json` / `error.txt` when non-empty.
   (The diff patch artifact lands with plan P1-4.)

## 2. Phase 2 — async trigger on the existing run routes

1. `RunBody` gains `#[serde(default)] pub async_mode: bool`
   (`routes.rs:351`). When true, `run_blueprint_handler` and
   `run_task_handler` return `202 Accepted` + JSON
   `{ "run_id": …, "status": "running", "events_url": "/api/runs/:id/events" }`
   instead of the SSE stream, after the same `execute_run` call.
   Non-interactive callers acquire a **background** slot permit, not
   the interactive `run_slots` (same split as the scheduler).
2. Accept `?async=1` as a query alias on both POST routes for
   curl-style callers that cannot set a body field.
3. SSE default unchanged: when `async_mode` is false/absent the
   response is byte-for-byte today's stream.

## 3. Phase 3 — JSON read API (global, run-id addressed)

New routes on the auth-protected subtree (all `RequireAuth` + CSRF on
mutations + `for_user`; cross-user → invisible 404):

- `GET /api/runs/:run_id` → `run_to_json` + `events_count` +
  `artifacts` list + `pending_approvals` count.
- `GET /api/runs/:run_id/events?after=<seq>&limit=<n>` → JSON array
  of `{ seq, ts, event }` (event = the `RunEvent` JSON), capped at
  `limit` (default 200, max 1000). This is the poll contract.
- `GET /api/runs/:run_id/events/stream` → SSE re-attach: replay
  persisted events with `seq > after`, then tail the live channel if
  the run is still running (bridges a reconnecting client onto the
  same run). Optional in v1 — decide in §5.
- `GET /api/runs/:run_id/artifacts` → list; `GET
  /api/runs/:run_id/artifacts/:name` → download with the stored
  content-type and a size cap on read.
- `POST /api/runs/:run_id/approvals/:approval_id` → alias of the
  existing per-blueprint decide handler, so external agents never need
  the blueprint name; `GET /api/runs/:run_id/approvals` likewise.
  The existing `/api/blueprints/:name/runs/...` paths stay (UI uses
  them).

Keep `GET /api/blueprints/:name/runs/:run_id` as-is (UI depends on it);
the new global routes are additive.

## 4. Decision: extend existing routes (recommendation for §7 item 8)

Extend `/api/blueprints/:name/run` + `/api/tasks/:name/run` with
`async_mode` and add the run-id-addressed `/api/runs/:id/*` read
surface — **do not** create a separate `/api/harness/*` tree in v1.
Rationale: runs already have a global id and a per-user row; a second
route tree would duplicate auth/CSRF/rate-limit wiring and split the
audit trail. `/api/harness/*` can still be added later as a thin
alias if an external consumer asks for a stable product namespace.

## 5. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | migration `0028` + `run_events`/`run_artifacts` repos (both engines) + dual-write in `execute_run` + prune/delete cascade + unit tests | M | none |
| 2 | `async_mode` on both run POSTs + `202` JSON response + background slot; e2e: start async, poll events to `RunFinished`, row matches | S–M | phase 1 |
| 3 | `/api/runs/:id` + `/events` + `/artifacts` read routes + approvals alias; e2e incl. cross-user 404, CSRF, caps | M | phase 1 |
| 4 | optional SSE re-attach `/events/stream`; decide after phase 3 feedback | S | phases 1–3 |
| 5 | docs sync (`docs/architecture.md` route table, `docs/blueprints.md` run API section, README curl examples) + e2e in `crates/nagent-server/tests/` | S | all |

## 6. Invariants (never regress)

- Every new route sits behind `RequireAuth`, CSRF on mutations,
  `for_user(user.id)` scoping; cross-user access is an invisible 404.
  No route dispatches to an agent by name (AGENTS.md §9).
- No credential in events, artifacts, logs, or error bodies (AGENTS.md
  §6): `NodeAwaitingApproval.preview` is already capped + redacted;
  artifacts inherit that. Audit rows carry ids/statuses/outcomes only.
- Untrusted-output fencing unchanged: `NodeOutput` from `tool.*` /
  `input.*` stays fence-wrapped when fed to an LLM node.
- Caps: per-run wall clock (`max_run_seconds`), per-user run slots,
  event count/bytes caps, artifact size cap — a polling client cannot
  turn into a resource-exhaustion vector; on-request rate limiting
  applies to the new GETs like every other route.
- SSE interactive path byte-identical when `async_mode` is off; the
  e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`, blueprints
  e2e, voice) stay green.
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); runtime `sqlx::query` only (no compile-time macros
  yet); English-only content (§1); docs synced in the same commit
  (§5).

## 7. Open questions

1. SSE re-attach endpoint (`/events/stream`) in v1 or later?
   (Recommend: later — polling covers external agents; re-attach is a
   UI concern.)
2. Retention: events pruned with the run row only, or a separate
   longer TTL for `run_events` (e.g. keep events 7 days after the run
   row is pruned)? (Recommend: same lifecycle as the run in v1.)
3. Should `POST /api/tasks/:name/run?async=1` also accept a
   `webhook`-style callback URL to POST the final event to? (Recommend:
   no — HMAC receiver exists for inbound; outbound callbacks are a
   separate decision.)
4. Max artifact size and whether binary artifacts (patch files) are
   stored as BLOB — patch export comes with P1-4; keep `body` TEXT for
   v1 and add a `patch` artifact kind in P1-4.
