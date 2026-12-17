# Polling monitors

`monitors/` — the change-based sibling of the cron scheduler
(`docs/scheduler.md`). A monitor polls a GitHub repo on a fixed interval
and launches the bound task's headless run when something new appears —
the pull-based complement to the webhook receiver (`docs/webhooks.md`),
for instances behind NAT without a public endpoint, GitHub Enterprise
Server, or event types GitHub does not webhooks.

Plan `1797490828000` (consolidated §2.6 item 2, P1-4), migration
`0047`. Same posture as the scheduler: master switch, DB-is-source-of-
truth, claim-before-spawn, per-user background slots.

## What a monitor is

A `monitors` row binds ONE task to a `(kind, repo)` watch with a
persisted `cursor` and a fixed `interval_secs`:

| field | meaning |
| --- | --- |
| `name` | per-user unique label |
| `kind` | what to poll — `github_prs` in v1 |
| `repo` | `owner/repo` (no wildcard) |
| `interval_secs` | gap between two polls (≥ `[monitors].min_interval_secs`) |
| `cursor` | JSON state compared against each poll — `{"max_number": N}` for `github_prs` |
| `task_id` | the task launched on a trigger (cascade-deleted with the task) |
| `next_check_at` | the supervisor's due-cursor (advanced at claim time) |
| `last_checked_at` / `last_run_id` | observability |

## The loop

`[monitors].tick_secs` (default 30) a tick:

1. select due enabled monitors (oldest `next_check_at` first, capped at
   `max_due_per_tick`);
2. **claim** each by advancing `next_check_at` to `now + interval_secs`
   *before* polling — a crash mid-poll never re-triggers the monitor;
3. poll the repo through the existing `GithubClient` (L1/L2 cache +
   `If-None-Match` revalidation — a `304` does not consume the GitHub
   primary rate limit, so idle polling is nearly free);
4. compare the highest PR number against the cursor:
   - **first check** (empty cursor) → seed the cursor, never trigger (a
     freshly bound monitor must not fire a run storm over existing PRs);
   - `max_number > cursor` → launch the bound task's run
     (`blueprint_runs.source = 'poll'`), advance the cursor, link
     `last_run_id`;
   - nothing new → stamp `last_checked_at`, cursor untouched.

A poll failure (network, 401, GitHub not configured) leaves the cursor
untouched — the next interval retries. Run-slot exhaustion also leaves
the cursor untouched (the new PRs are still "new" next interval).

## Config

`[monitors]` section (mirrored by `MONITORS_*` env vars, see
`docs/examples/config.toml.example`):

| key | env | default | meaning |
| --- | --- | --- | --- |
| `enabled` | `MONITORS_ENABLED` | `true` | master switch — no routes, no supervisor when `false` |
| `tick_secs` | `MONITORS_TICK_SECS` | `30` | supervisor tick period |
| `min_interval_secs` | `MONITORS_MIN_INTERVAL_SECS` | `60` | minimum gap between two polls (write-time enforced) |
| `max_per_user` | `MONITORS_MAX_PER_USER` | `10` | per-user monitor cap |
| `max_due_per_tick` | `MONITORS_MAX_DUE_PER_TICK` | `5` | max monitors claimed per tick |
| `run_slots` | `MONITORS_RUN_SLOTS` | `1` | per-user concurrent background run slots |

The subsystem requires `[blueprints].enabled` (a monitor runs a task)
and `[auth.credentials].key` (the poll uses the user's vault GitHub
token). The routes mount only when both hold.

## HTTP surface

| method | path | meaning |
| --- | --- | --- |
| `GET` | `/api/monitors` | every monitor of the caller, joined with its task name |
| `POST` | `/api/monitors` | create `{name, kind, repo, interval_secs, task, enabled?}` |
| `PUT` | `/api/monitors/:id` | partial update |
| `DELETE` | `/api/monitors/:id` | remove it (runs already made are kept) |

All routes sit on the auth-protected subtree (CSRF on mutations). A
monitor binds to a TASK (never a bare blueprint) so the stored `params`
are part of the polled run, with the same headless gate as the scheduler
and the webhook bindings (`validate_headless_graph`). The UI is the
**Monitor** button on a task row (Tasks view).

## Auth, privacy, limits

A poll reads the public-ish `GET /repos/{owner}/{repo}/pulls` endpoint
with the user's own vault token; only the number/status fields are read
and the cursor stores a number. No monitor stores content. The monitor
launches the same headless runs as a schedule: gated tools park on a
`pending_approvals` row, `email_send` always asks, and `github_create_pr`
stays the human-gated draft output node — a monitor never pushes or
merges. Outcomes are audited (`monitor_run_ok` / `monitor_run_failed`,
`monitor_create` / `monitor_update` / `monitor_delete`).

v1 kinds: `github_prs` only. `github_notifications` / `github_issues`
are flagged follow-ups (notifications are already covered by the
scheduled daily-digest pattern). A repo covered by both a webhook
binding and a monitor can trigger two runs for one event — pick one
path per repo.