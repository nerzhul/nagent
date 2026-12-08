# Scheduler — cron schedules over tasks

Plan 1796658886857 Axis 3 (P0-3). The scheduler lets a **task** run on a
clock, headless, without a browser attached. It is built on top of the
blueprints subsystem ([`docs/blueprints.md`](blueprints.md)): a schedule
binds one 5-field cron expression to **one task** — never to a bare
blueprint — so the task's stored `params` are part of every scheduled
run. A scheduled run executes exactly what the task's Run button
executes (both paths share `blueprints::routes::resolve_task_run`).

## Data model (migration 0023)

- `schedules(id, user_id, task_id → tasks(id) ON DELETE CASCADE, cron,
  enabled, autonomy, report, next_run_at, last_run_at, last_run_id,
  created_at, updated_at)` with `UNIQUE(user_id, task_id)` — one
  schedule per task. Deleting a task cascades to its schedule;
  deleting a blueprint cascades tasks → schedules (migration 0020).
- `pending_approvals(id, user_id, run_id, tool_name, args_summary,
  status, decided_at, created_at)` — parks a headless tool call that
  needs human consent (Axis 3 §3.3). `args_summary` is capped and
  redacted before insert; it never carries a credential (AGENTS.md §6).
  The table ships with the scheduler; the approve/deny HTTP surface
  lands with blueprints v2 `tool.*` nodes.
- `blueprint_runs` gains `source` (`manual` | `schedule` | `webhook`)
  and `schedule_id` (SET NULL when the schedule is deleted), so the
  Runs view can filter headless runs and link them to their schedule.

`next_run_at` is precomputed by the server (UTC, `YYYY-MM-DD HH:MM:SS`
so the lexicographic TEXT compare matches sqlite's
`CURRENT_TIMESTAMP`) and is the supervisor's due-cursor.

## Supervisor

One loop is spawned at boot from `app::build_app` (same pattern as the
documents purge job): every `[scheduler].tick_secs` seconds it selects
`enabled AND next_run_at <= now` (capped at `max_due_per_tick`), then
for each due schedule:

1. acquires a background run slot (separate semaphore from the
   interactive `run_slots` — `[scheduler].background_run_slots`),
2. **claims** the schedule by advancing `next_run_at` to the next
   occurrence *before* spawning — a crash mid-run can never
   re-trigger it,
3. resolves schedule → task → blueprint + `params` and starts a
   headless run via `blueprints::routes::execute_run` with
   `source = "schedule"`,
4. records `last_run_at` / `last_run_id` on the schedule.

There is deliberately **no catch-up**: a run missed while the server
was down is skipped, `next_run_at` simply moves to the next future
occurrence. The DB is the source of truth, so restarts and schedule
edits need no in-memory sync. Per-run wall clock is
`[blueprints].max_run_seconds`; output caps and audit rows
(`schedule_run_ok` / `schedule_run_failed`, `schedule_create_ok`, …)
apply exactly like manual runs. Audit rows carry names/statuses only,
never run outputs or credentials (AGENTS.md §6).

## UI

The **Tasks** tab (`static/tasks-view.js`) exposes the scheduler: each
task row has a **+ Schedule / Schedule** button and, when a schedule
exists, a line under the task showing the cron expression, the paused
state and the next run time. The schedule sandbox edits cron / enabled
/ autonomy / report, and offers **Run now** (one headless run, cron
cadence unchanged) and **Remove**. The **Recent runs** list badges
non-manual runs with their `source` (`scheduled`, …). All strings are
English; the sandbox reuses the task-sandbox styles.

## HTTP surface

Mounted on the auth-protected subtree next to the blueprints routes
(only when `[scheduler].enabled` and blueprints are on):

| Method | Path | Meaning |
| --- | --- | --- |
| `GET` | `/api/schedules` | all of the caller's schedules, joined with task names |
| `GET` | `/api/tasks/:name/schedule` | the schedule bound to one task (404 when none) |
| `PUT` | `/api/tasks/:name/schedule` | create-or-replace (upsert; 200 with `{"created": bool, "schedule": …}`) |
| `DELETE` | `/api/tasks/:name/schedule` | remove it (204 / 404) |
| `POST` | `/api/tasks/:name/schedule/run-now` | trigger one headless run now (202 + `run_id`); does NOT move `next_run_at` |

`PUT` body: `{ "cron": "0 9 * * *", "enabled": true, "autonomy":
"l2", "report": "chat_session" }` — all but `cron` optional. On create
the defaults are `enabled = true`, `autonomy = "l2"`,
`report = "chat_session"`; on update, omitted fields keep their stored
values. Validation at write time:

- `cron` must parse as a 5-field expression
  (`nagent_support::cron`: `*`, `*/n`, `a`, `a-b`, `a-b/n`, comma
  lists, 3-letter month/weekday names, dow `0`-`7` with `7` =
  Sunday, dom/dow OR semantics) and have an occurrence within 5 years;
- the gap between its first two occurrences must be at least
  `[scheduler].min_interval_minutes`;
- the task must exist and belong to the caller, the per-user schedule
  cap (`max_schedules_per_user`) must not be reached, and the task's
  blueprint graph must not contain `tool.*` nodes (rejected with 400
  until blueprints v2 lands — a headless run has nobody to click
  "approve");
- `autonomy` must be `l0`..`l3` (write tools are never eligible for
  `l3`), `report` must be `chat_session` | `none`.

`run-now` goes through the background slot semaphore (429 when
exhausted) and records `source = "schedule"` on the run.

## Configuration

`[scheduler]` in the config file (see
[`docs/examples/config.toml.example`](examples/config.toml.example));
env vars always win over TOML:

| TOML key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `enabled` | `SCHEDULER_ENABLED` | `true` (auth + blueprints on) | kill switch: no routes, no state, no supervisor |
| `tick_secs` | `SCHEDULER_TICK_SECS` | 30 | supervisor tick period |
| `min_interval_minutes` | `SCHEDULER_MIN_INTERVAL_MINUTES` | 5 | minimum gap between two runs of one schedule (enforced at write time) |
| `max_schedules_per_user` | `SCHEDULER_MAX_PER_USER` | 20 | per-user schedule cap |
| `background_run_slots` | `SCHEDULER_BACKGROUND_RUN_SLOTS` | 1 | per-user concurrent background run slots (separate from interactive runs) |
| `max_due_per_tick` | `SCHEDULER_MAX_DUE_PER_TICK` | 10 | max schedules claimed per supervisor tick |

## v1 limits (non-goals)

No catch-up of missed runs; one schedule per task; no cross-user
sharing; no `tool.*` blueprint nodes in scheduled tasks (no headless
approvals yet — the `pending_approvals` table is ready, the
approve/deny route lands with blueprints v2); the `report =
"chat_session"` channel is stored but the run outcome is reported
through the persisted `blueprint_runs` row (visible in the Runs view)
until the `output.chat_session` node ships; no server→browser push
(the server has no WebSocket — the Tasks/Runs UI polls). Webhook
deliveries are already accepted by `POST /api/webhooks/github` (see
[`docs/webhooks.md`](webhooks.md)) and parked as `pending`
`webhook_events` rows; draining them into `source = "webhook"` runs is
the next step.
