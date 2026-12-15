# Plan — L2 daily proactive brief (consolidated §3.5, backlog P2-7)

> **Status: implemented 2026-12-15** (working tree, pending commit).
> Delivered: `blueprints/inputs.rs` (5 `input.*` providers + specs,
> 2 unit tests), `blueprints/templates.rs` + embedded
> `templates/daily-brief.json` (4 unit tests), the list/install routes
> (`GET /api/blueprints/templates`,
> `POST /api/blueprints/templates/:name/install`), the shared-hub
> `schedule_report` push (`ServerEvent` variant + `deliver_chat_report`
> broadcast + `BlueprintsState.{hub, default_model}`), the client
> (`activity.js` schedule_report branch, Blueprints-tab templates panel
> with Install — UI-verified headless), and docs sync (`blueprints.md`,
> `scheduler.md`, `ui_features.md`, `architecture.md`).
> Deviations from the sketch below: (1) `default_model` is threaded
> from the **config** into `BlueprintsState` at build time rather than
> read from the runtime `LlmState` — production always wires the proxy
> (`app.rs`: `[llm].enabled = false` only disables the *internal*
> provider), but the test harness builds no `LlmClient`, so the config
> value is the source that works everywhere; (2) the client loads
> templates once
> (`templatesLoaded` guard — they are static per instance); (3) tests
> landed as: install/list e2e + reminders-provider run e2e
> (`blueprints_e2e.rs`), `schedule_report` broadcast e2e
> (`schedules_e2e.rs`), and the node-types snapshot test renamed
> `node_types_meta_lists_v1_plus_l2_types` (10 types).
>
> **Post-review correction (2026-12-15, operator feedback):** an
> intermediate design persisted the last chat model per user
> (`user_preferences.llm_last_model`, migration 0044) and resolved the
> digest's `__instance_default__` sentinel to it at run time. The
> operator rejected it: the brief must use **the blueprint node's own
> LLM, selectable in the UI**. That excursion was fully reverted (no
> migration, no DB column, no proxy write, no runtime resolution) —
> the installed row bakes the concrete `[llm].default_model` at install
> and the blueprint editor's model combobox (fed by
> `/api/features` → `llm_model_groups`: internal models when enabled +
> the caller's per-user provider full ids even when internal is
> disabled) is the selection surface; `run_llm` hands the node's model
> to `resolve_upstream` as-is, so per-user `provider/model` ids work.
>
> **Second correction (2026-12-15, operator: « les blueprints ne
> devraient pas dépendre de l'instance »):** the guidance-only fix was
> rejected — blueprints must run on the caller's own configured
> providers. Now `run_llm` resolves a **bare** model id against the
> caller's enabled per-user providers whenever the internal provider is
> off (`internal_provider_disabled` mirrors `resolve_upstream`: boot
> config + per-user override); `provider_full_id_for_bare_model`
> fetches each provider's model list best-effort (degrading to its
> `default_model`, same contract as `/api/features` groups, filtered by
> `visible_models`) and maps exactly-one-hit → full `provider/model`
> id, several → ambiguity error listing them, none → fall-through to
> the usual resolution error, whose hint is now provider-first (no
> "enable `[llm].enabled`" push). Internal-enabled setups keep the
> previous bare → internal behaviour untouched. The editor warning
> fires only when a bare id is offered by none of the listed provider
> groups. 4 unit tests (`provider_scan_tests`).
>
> Scope: consolidated global plan §3.5 L2 — "a shipped, customizable
> scheduled blueprint aggregating inbox / calendar / GitHub
> notifications / reminders / weather into one chat message + browser
> notification. Builds on the scheduler + §2.6 input nodes + L1.
> Channel: chat bubble (recommended, §7-21)." Backlog P2-7 ties it to
> the §2.6-4 input nodes ("on top of P1-6 input nodes + scheduler").
> Written 2026-12-15 against HEAD `df392bd`+ (post-H2).

## 0. Architecture decisions (and why)

1. **Blueprint-based, not a bespoke supervisor.** §3.5 says "shipped,
   customizable scheduled blueprint" and P2-7 says "on top of
   P1-6 input nodes + scheduler". The cron `schedules` spine
   (migration 0023, `scheduler/` module, tested) + `report =
   "chat_session"` delivery (`deliver_chat_report` → latest chat
   session) already exist. L2 = the shipped graph + the input nodes +
   the missing notification push. No new supervisor, no new table, no
   migration.
2. **Five dedicated `input.*` providers (§2.6 item 4), not `tool.*`
   nodes.** Three reasons, all decisive:
   - **Customizable**: `resolve_task_run` merges task `params` into
     `input.*` node configs only — `tool.*` args are frozen in the
     graph. The brief must be customizable (weather location, limits).
   - **Unattended execution**: every `github_*`/`email_*`/`caldav_*`
     read agent is always-`NeedsConfirmation` → in a headless run it
     parks on `pending_approvals` until decided or the 300 s deadline
     — a daily brief would never fire unattended without per-tool
     permanent grants. `input.*` providers run ungated (precedent:
     `input.github_pr`, `input.shortcut_story`), the schedule itself
     being the user's explicit consent.
   - **`reminder_*` / `get_weather` are not in the default
     `[blueprints].tool_agents` allowlist** — `input.*` node types
     need no allowlist change (security surface unchanged).
   Each provider delegates to the existing agent (vault credentials,
   host allowlists, error redaction, output projection come for free)
   except `input.reminders`, which reads the reminders store directly
   (no feature dependency).
3. **Channel: chat bubble + browser notification (§7-21
   recommendation).** The chat message is the durable channel
   (`deliver_chat_report` persists it in the session history —
   survives offline at fire time). The browser notification is the
   ephemeral push: new `ServerEvent::ScheduleReport` broadcast through
   the shared `EventHub` right after the report is posted (the hub doc
   comment already anticipates "run notifications" as a future
   subscriber). **Email stays out** — §7-21 is an open operator
   decision; v1 ships the recommended channel only.
4. **Schedule model: the existing UTC cron stays.** "User-chosen
   time" = the user's cron line (`0 7 * * *`); the UI and docs state
   cron is evaluated in UTC. Timezone-aware daily times are a
   follow-up (would need a new schedule model — deliberately out of
   v1 scope).
5. **Shipped template = `include_str!`-embedded graph + install
   route.** Blueprints are per-user DB rows; "shipped" means the
   binary carries the reference graph and `POST
   /api/blueprints/templates/:name/install` materializes blueprint +
   task rows for the caller. Customization afterwards: task `params`
   (input node fields), duplicate + edit the installed graph, or the
   schedule's cron/report/autonomy.
6. **No migration, no config knob, no new feature flag.** The
   subsystem rides on blueprints + auth + reminders (the WS transport
   lives in the reminders router; with `[reminders].enabled = false`
   the brief still posts to chat, the push is simply absent — the
   client WS is gated on the `reminders` feature anyway).

## 1. Input providers (`blueprints/runtime.rs` + new `blueprints/inputs.rs`)

Registered in `extra_node_descriptors` (category `Input`, JSON-schema
`schema` describing the config) and dispatched from `run_input`:

| Provider | Config (defaults) | Delegates to |
| --- | --- | --- |
| `input.email_inbox` | `folder="INBOX"`, `limit=20`, `since_hours=24` | agent `email_list_inbox` (`since` = now−24h RFC 3339) |
| `input.caldav_today` | `max_events=30` | agent `caldav_list_events` `{window:"today"}` |
| `input.github_notifications` | `unread_only=true`, `limit=20` | agent `github_list_notifications` |
| `input.reminders` | `within_hours=48` | direct store read: pending rows with `fire_at <= now + window`, fire_at ASC, cap 20 |
| `input.weather` | `location=""`, `days=1` | agent `get_weather` `{location, days}` |

- Agent delegation: `self.agents.get(name)` (**no** tool_agents
  allowlist check — the explicit node type is the gate, matching
  `input.github_pr`) + `self.user_ctx(ctx)` + `agent.invoke` → the
  agent's JSON envelope is the node output text.
- Agent not registered (feature off) → `RuntimeError::Failed` (the
  graph's `on_error` decides; the shipped template uses `skip` on
  every source node so a missing integration degrades to a missing
  section, never a dead run).
- `input.weather` with empty location → graceful empty output +
  `meta.skipped` note (the default install has no location until the
  user sets it via task params — no warning spam on every run).
- Outputs are untrusted-fenced downstream by `render.rs` (all
  `input.*` ports wrap in `<untrusted_input>`) — the digest prompt
  repeats the fence discipline.

## 2. Shipped template + install

- `crates/nagent-server/src/blueprints/templates/daily-brief.json`
  (embedded via `include_str!` in a small `blueprints/templates.rs`
  registry): five source nodes (all `on_error: "skip"`) →
  `llm.prompt` (no `model` key → server default; system prompt with
  the untrusted-fence discipline; five ports) → `output.text`. Node
  ids: `inbox`, `cal`, `notif`, `rem`, `weather` (stable — task
  params key on them).
- Routes (blueprints router, auth subtree):
  - `GET /api/blueprints/templates` → `[{name, description, graph}]`.
  - `POST /api/blueprints/templates/:name/install` → creates the
    blueprint + task (`daily-brief`) for the caller; 409 when either
    name exists (message points at duplicate/edit); 201 with both
    rows. Install does NOT create a schedule (the user picks the
    time — Tasks tab schedule form, existing UI).
- Template description carries the setup hints (cron is UTC; set the
  weather location via task params; sources need their vault
  credentials configured).

## 3. Notification push (hub lift + `ServerEvent::ScheduleReport`)

- `build_reminders_state` takes the `Arc<EventHub>` as a parameter
  (app.rs builds it once; testing.rs mirrors). `build_blueprints_state`
  gains `hub: Option<Arc<EventHub>>` → `BlueprintsState.hub`.
- `ServerEvent::ScheduleReport { run_id, task, session_id, body }`
  (wire `schedule_report`; body = the posted report body, already
  capped at 16 KiB).
- `deliver_chat_report` broadcasts after a successful append
  (best-effort; hub `None` → skip silently). Every scheduled
  blueprint run with `report="chat_session"` notifies — the hub doc's
  "run notifications" subscriber, not brief-specific.
- Client `chat/activity.js`: on `schedule_report` →
  `notifyUser(preview)` (first ~120 chars) + **view-only** assistant
  bubble via `pushViewMessage` when `evt.session_id` is the open
  session (no re-POST — the server persisted it; a reload fetches the
  durable copy) + `nagent:activity-changed`. No TTS (digests are long).
- Catch-up story: offline at fire time → the message is in the
  session history (durable); the push is missed by design (no
  notification inbox in v1 — documented).

## 4. Templates UI (Blueprints tab)

`blueprints-view.js` (194 lines) + `index.html` `#view-blueprints`:
a compact "Shipped templates" panel — list (name + description),
Install button per template, 409 → toast pointing at the existing
row. After install the task appears in the Tasks tab (existing
schedule form + run-now). Zero new mount points.

## 5. Test plan

- **Template validation** (`blueprints_e2e.rs`): the embedded
  `daily-brief` graph validates against the default descriptors +
  allowlist (mirrors `shipped_reference_blueprints_validate`).
- **Providers** (e2e via a minimal graph `input.reminders →
  output.text`, run headless): seeded reminders appear in the run
  output; `input.weather` empty-location → graceful skip; agent
  missing/credentials missing → `on_error:"skip"` keeps the run alive
  with a warning.
- **Install e2e**: install → blueprint + task exist (GET), re-install
  → 409, task params update the weather node config on the next run.
- **Push e2e** (`schedules_e2e.rs` pattern): `hub.subscribe(user)` →
  schedule `run-now` with `report="chat_session"` → `schedule_report`
  frame received + chat message persisted; `report="none"` → no
  frame.
- Regression: `cargo test -p nagent-server`, `cargo test -p
  nagent-blueprints`, existing suites green.

## 6. Documentation sync (AGENTS.md §5)

- `docs/blueprints.md`: the five `input.*` node types, templates +
  install + customization (task params / duplicate / schedule).
- `docs/scheduler.md`: fix the stale "no server→browser push" line —
  scheduled reports now broadcast `schedule_report`.
- `docs/ui_features.md`: Blueprints tab templates panel; brief
  notification + view-only bubble.
- `docs/architecture.md`: `ServerEvent` extension + the shared hub
  (reminders ⇄ blueprints).
- No config/env/build surface changes (no new knob, no migration, no
  allowlist change) — stated explicitly per §5.

## 7. Phases

1. **P1** providers: `inputs.rs` + descriptors + `run_input` arms.
2. **P2** template JSON + `templates.rs` + list/install routes.
3. **P3** hub lift + `ServerEvent::ScheduleReport` + broadcast.
4. **P4** client: activity.js branch + templates panel.
5. **P5** tests (e2e + regression).
6. **P6** docs sync + full validation (`cargo fmt`,
   `cargo build --all-targets`, `cargo clippy`, `cargo test`,
   `deno test scripts/`).

Commit: separate explicit instruction (AGENTS.md §7).

## 8. Out of scope (recorded)

- Email channel (§7-21 open operator decision).
- Timezone-aware daily times (cron stays UTC; follow-up).
- Quiet hours (§7-22).
- Notification inbox / catch-up for pushes (chat history is the
  durable channel).
- P1-6 items 1–3 (webhook drain, polling monitors, schedules in
  settings export) — only item 4's brief-relevant subset lands here.