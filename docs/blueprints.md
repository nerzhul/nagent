# Blueprints and tasks — per-user node-graph pipelines

A **blueprint** is a per-user directed acyclic graph of typed nodes that
chains textual processing steps: input nodes fetch or hold text, an
`llm.prompt` node sends a templated prompt to a configured LLM provider,
and an `output.text` node is the terminal sink. A **task** is a named
shortcut (the `/name` chat command) pointing at one blueprint. The
**Blueprints** tab is a node-graph editor (palette → canvas →
pins/edges → inspector); running a blueprint shows a live step-by-step
view as each node executes.

The graph engine is a pure crate, `crates/nagent-blueprints` (graph
model, validation, topological execution, `{{port}}` template rendering
behind the `Runtime` trait); only `nagent-server` depends on it. The
HTTP + persistence layer lives in `crates/nagent-server/src/blueprints/`
(see `docs/architecture.md`). Blueprints and tasks replaced the old
saved-prompts system: the baseline migration creates the `blueprints`,
`tasks` and `blueprint_runs` tables and drops `saved_prompts` along with
its `/api/prompts*` routes.

Blueprints are per-user, so the whole subsystem is mounted only when
`auth.enabled = true` and a credentials key is configured
(`[auth.credentials].key`); with `[blueprints].enabled = false`
(`BLUEPRINTS_ENABLED=false`) the `/api/blueprints*` and `/api/tasks*`
routes are not registered at all.

## Node types

v1 shipped five node types; the L2 daily brief (plan `1797365547598`,
consolidated §2.6 item 4) added five `input.*` data providers, for ten
total (plus the v2 `tool.<agent>` kind below).
`GET /api/blueprints/meta/node-types` returns the descriptors (the
editor palette is built from it).

| Type | Category | Input ports | Output `out` | Config |
| --- | --- | --- | --- | --- |
| `input.text` | input | none | yes | `text` — constant text; overridable per run via `inputs[node_id]`, capped by `max_text_bytes`. These nodes are the blueprint's input parameters, i.e. what a task fills in |
| `input.github_pr` | input | none | yes | `repo` (`owner/repo`), `number` (positive int or `"latest"`), `account?` (named GitHub account, default `default`), `mode`: `detail` \| `diff` \| `files` \| `commits` \| `comments` \| `reviews` \| `ci` |
| `input.shortcut_story` | input | none | yes | `mode`: `detail` \| `comments` \| `search`; `id?` (detail/comments), `query?` + `limit?` (search, clamped 1–100, default 10) |
| `input.email_inbox` | input | none | yes | `folder?` (default `INBOX`), `limit?` (1–100, default 20), `since_hours?` (default 24; `<= 0` disables the lower bound) — recent IMAP messages (vault `email_imap`) |
| `input.caldav_today` | input | none | yes | `max_events?` (1–1000, default 30) — today's events (vault `caldav`); the UTC day window is resolved server-side |
| `input.github_notifications` | input | none | yes | `unread_only?` (default true), `limit?` (1–100, default 20), `account?` — the user's GitHub notification feed (review requests, mentions, CI) |
| `input.reminders` | input | none | yes | `within_hours?` (default 48) — upcoming + overdue pending reminders from the reminders store |
| `input.weather` | input | none | yes | `location` (required — city, `lat,lon`, postal code or IATA), `days?` (1–14, default 1) — needs `WEATHER_API_KEY` |
| `llm.prompt` | llm | `input` (primary; any named port works) | yes | `model` — a `provider/model` full id (bare id = `internal`), resolved like the chat proxy; `system?`, `template` with `{{port}}` placeholders, `temperature?`, `max_tokens?`, `reasoning_level?` (`off` \| `low` \| `medium` \| `high`; absent/`auto` = provider default — set from the same model combobox as the chat, chevron on the model row), `on_error`: `stop` (default) \| `skip` |
| `tool.<agent>` | tool | `input` (primary; any named port works) | yes | v2: one allowlisted chat agent per node — see below |
| `output.text` | output | `in` | no | `format`: `text` (default) \| `markdown` |

The five L2 `input.*` providers are the daily-brief data sources. They
are **ungated**: unlike a `tool.<agent>` node they never park on the
confirmation ladder (the explicit node type in the user-authored graph
is the gate, and a schedule is the user's consent), they are **not**
subject to the `[blueprints].tool_agents` allowlist, and their config
fields **are** customizable per task — `resolve_task_run` merges task
`params` into `input.*` node configs only (e.g. set the weather
`location` via `PUT /api/tasks/:name`). Each delegates to the matching
chat agent (vault credentials, host allowlists and error redaction come
for free) except `input.reminders`, which reads the reminders store
directly. A provider whose agent is not registered (feature off) or
whose credentials are missing fails the node; the shipped `daily-brief`
template sets `on_error: "skip"` on every source so a missing
integration degrades to a missing section, never a dead run. Outputs
are untrusted-fenced downstream like every `input.*` fetch.

## v2: `tool.<agent>` nodes

A `tool.<agent>` node calls one registered chat agent mid-run (roadmap
1796658886857 §3.4 item 3 / §4.2 P1-2) — e.g. `tool.github_get_pr_files`,
`tool.local_read_file`, `tool.local_exec`. Which agents are exposed is
fail-closed: the `[blueprints].tool_agents` allowlist (exact names or
`prefix_*` wildcards; default `["local_list_files", "local_read_file",
"github_*", "email_*", "caldav_*", "shortcut_*"]`) intersected with the
actually-registered agents. An entry matching no compiled-in agent is
ignored, and a graph referencing a non-allowlisted `tool.*` type is
rejected at save time (400) and again at run time. The default covers
the integration agents the reference blueprints are made of — the
allowlist only decides which node types exist, **not** consent (see
the ladder below). Machine-touching agents (`local_write_file`,
`local_edit_file`, `local_exec`) and MCP tools are NOT default-on:
add them explicitly when a blueprint needs them.

Config: `args` — a JSON object whose **string leaves** may contain
`{{port}}` placeholders, rendered against the node's incoming edges
exactly like an `llm.prompt` template (non-string leaves pass through, so
`"argv": ["cargo", "test"]` stays structural). A missing or null `args`
config means "call with no arguments": the engine hands the runtime an
empty object. `on_error` works as on
`llm.prompt`. The node's output text is the agent's JSON result, capped
by `max_node_output_bytes`, and is treated as **untrusted** downstream:
when it feeds an `llm.prompt` template it is wrapped in the same
`<untrusted_input>…</untrusted_input>` fence as `input.*` fetches.

**Argument validation (plan P1-7).** The rendered `args` are validated
against the agent's `parameters_schema()` by the shared central validator
before the confirmation ladder runs — an invalid call fails the node with
the validator's bounded, redacted summary (tool name + safe field paths /
failed keywords, never raw values) instead of parking an approval or
invoking the agent. `resolve_tool_agent` is the single choke point for
both `tool_preview` and `run_tool`, so an invalid call fails before a
`pending_approvals` row is created and is validated again before
execution. The same gate protects the `input.*` providers
(`blueprints/inputs.rs`): the arguments they build from the node config /
task params are schema-checked before the delegated agent runs.

Editor UX: `GET /api/blueprints/meta/node-types` exposes each
`tool.<agent>` descriptor with a `schema` field (the agent's
`parameters_schema()`) and a `hint` truncated to 80 chars for the
palette (the editor clamps it to two lines). When a schema has
`properties`, the node inspector renders **one form field per
property** — string → text input (`{{port}}` placeholders allowed),
integer/number → number input, boolean → true/false select,
`enum` → select, `required` entries marked `*` — writing typed
values into `config.args`. A "Raw JSON" toggle switches back to the
JSON textarea; the stored graph format is always the JSON `args`
object, the form is only an editor view.

Confirmation ladder per node, same as the chat tool loop: if the agent's
`requires_confirmation` allows the call it runs immediately; a persisted
per-user grant (Settings → Tools "Toujours autoriser", honored only when
the agent's `allow_permanent_override()` is true — pinned tools like
`email_send` and the sandboxed write tools opt out) skips the park; a
task-scoped grant (HL2, see the Tasks section) would skip it for that
task's runs only, audited as `decided_by = "scoped_grant"` — but no
product surface creates scoped grants in v1, so a gated call always
parks; otherwise the call is **parked**: a `pending_approvals` row is persisted
(`run_id`, `tool_name`, capped `args_summary` — never a credential,
AGENTS.md §6) and the run blocks until a human decides or the run
deadline (`max_run_seconds`) expires. The SSE stream announces the pause:

| Event | Payload |
| --- | --- |
| `run_started` | `{run_id}` — first frame of every run |
| `node_awaiting_approval` | `{node_id, agent, preview: {reason, args, approval_id}}` |

Decide a parked call (session auth + CSRF, scoped to the run's owner):

```
GET  /api/blueprints/:name/runs/:run_id/approvals              → {data: [approval…], count}
POST /api/blueprints/:name/runs/:run_id/approvals/:approval_id → {decision: "approved" | "denied"} → the row
```

A double-decide answers 409; a denied call fails the node (and the run
unless `on_error: "skip"`). This works identically for manual SSE runs,
scheduler runs (`source = "schedule"`) and webhook runs, so a headless
run never performs a gated write unattended. Reference blueprints:
[`examples/blueprints/pr-review.json`](examples/blueprints/pr-review.json),
[`examples/blueprints/issue-to-pr.json`](examples/blueprints/issue-to-pr.json)
and [`examples/blueprints/daily-digest.json`](examples/blueprints/daily-digest.json)
(the scheduled daily digest — needs `email_*` / `caldav_*` /
`shortcut_*` in `tool_agents`; see
[`docs/scheduler.md`](scheduler.md#headless-approvals-and-the-report-channel))
(validated by `blueprints_e2e.rs::shipped_reference_blueprints_validate`).

The two external input nodes resolve the caller's vault credentials
exactly like the pure-API dashboard endpoints and call the same
`nagent-github` / `nagent-shortcut` helpers, with the same allowlists,
two-tier cache and per-account rate-limit tracking. Their outputs are
capped per node.

## Typed ports (plan 1797432465368)

Ports carry a **type** — `text` (the legacy default), `number`, `bool`
or `json` — so a tool can hand another tool a real JSON value instead
of the stringified `{{port}}` template result. Every graph keeps
`version: 1`: graphs saved before typed ports have no declared port
types, every port stays `text`, and they validate and run unchanged.

**Where the types come from.** For `tool.<agent>` nodes the runtime
derives them from the agent's schemas: one typed **input** port per
`parameters_schema` property (`string` → `text`, `integer`/`number` →
`number`, `boolean` → `bool`, `object`/`array` → `json`, plus the
legacy untyped `input` template channel) and one typed **output** port
per `output_schema` property. An agent opts into typed outputs with
`Agent::output_schema()` — a JSON schema whose `x-extract` map gives,
per port, a JSON pointer (RFC 6901) resolved against the agent's
`{ok, data}` result envelope after the call (e.g.
`github_list_prs` exposes `number` ← `/data/pull_requests/0/number`).
A pointer that misses — schema drift — drops that port and records a
warning under the node output's `meta.port_warnings`; the node keeps
its text output and consumers fall back to it. A run never hard-fails
on drift.

**What may flow where** (enforced at save, 400, with the offending
node id): exact match always flows; any source flows into a `text`
port (the render sink — numbers, booleans and JSON stringify into it,
exactly like the legacy substitution); any source flows into a `json`
port. Everything else is rejected — **no silent coercion**:
`text → number|bool` (the stringified `"42"` the feature exists to
prevent), `number ↔ bool` and `json → number|bool` never flow. At run
time the engine overrides the rendered `args` with the edge value for
every incoming edge into a declared typed port; unwired args and edges
into the legacy `input` channel keep the template behavior, and
untrusted text content keeps the `<untrusted_input>` fence a typed
edge never bypasses. Parked approvals are unchanged — a typed edge
never bypasses consent.

**Editor.** `GET /api/blueprints/meta/node-types` exposes each
descriptor's `input_port_types` (name → type map) and `output_ports`
(`[{name, ty}]`); the canvas renders one pin per declared port with a
per-type colour and chip, highlights compatible pins while dragging,
and rejects an incompatible drop with a toast. The inspector locks an
edge-wired arg (the edge value wins at run time) and shows its source
node; the run view lists the typed values that flowed on each node's
output (`meta.ports`).

## Graph format

The graph is stored as plain JSON in the `blueprints.graph` column
(same posture as the old `saved_prompts.prompt`):

```json
{
  "version": 1,
  "nodes": [
    { "id": "n1", "type": "input.github_pr", "name": "PR #42",
      "position": { "x": 40, "y": 80 },
      "config": { "repo": "owner/repo", "number": 42, "mode": "diff", "account": "default" } },
    { "id": "n2", "type": "llm.prompt", "name": "Review",
      "position": { "x": 380, "y": 80 },
      "config": { "model": "internal/mistral-large-latest", "system": "…", "template": "Review this PR:\n{{input}}" } },
    { "id": "n3", "type": "output.text", "name": "Result",
      "position": { "x": 720, "y": 80 }, "config": { "format": "markdown" } }
  ],
  "edges": [
    { "id": "e1", "from": "n1", "from_port": "out", "to": "n2", "to_port": "input" }
  ]
}
```

Validation runs at save **and** at run (HTTP 400 with the validator's
message): unique node/edge ids, edges reference existing nodes and
declared ports, the graph is acyclic (Kahn; a cycle is rejected with
the cycle listed), every `llm.prompt` has at least one incoming edge
unless its template has no placeholder, `output.*` nodes are terminal,
node count ≤ `max_nodes`, and each config matches its descriptor.

In an `llm.prompt` template, `{{port}}` is replaced by the upstream
node's output text. When the upstream node is an `input.*` (external
data), the injected text is wrapped in the same untrusted-input fence
the tool loop uses (`<untrusted_input>…</untrusted_input>`), so PR or
story content cannot impersonate instructions. A missing or failed
upstream renders as an empty string and records a warning in the node's
meta.

An `llm.prompt` node fails loudly when the model returns no usable
answer (empty content or an unrecognized response shape): the error
describes the response shape — content type, message keys, finish
reason, usage — instead of silently yielding an empty output, and
`on_error` applies as usual. Structured content part arrays are read
through the shared normalizer (`nagent-llm::response`): text parts are
concatenated, reasoning parts skipped.

## Running a blueprint

Runs launch from the editor's **▶ Run** only. Run mode first shows one
labeled field per `input.text` node (label = node `name`, default =
node config `text`); submitted values go to the run endpoint as
`{"inputs": {node_id: text}}`. When the `sandboxes` feature is on, the
run form also shows a **required** sandbox dropdown (fed by `GET
/api/sandboxes`); the selected id goes as `sandbox_id` in the run
body and is ownership-checked server-side, so every bare run executes
inside a sandbox and its diff is reviewable in the run drawer. A run
launched from Discussion instead inherits the chat session's attached
sandbox (session header wins over the body field).

`POST /api/blueprints/:name/run` accepts
`{"inputs": {node_id: text}, "sandbox_id": "<uuid>"}` (`sandbox_id`
optional; 400 when it is unknown, foreign, or the sandbox subsystem
is off) and streams the execution as SSE:

`POST /api/blueprints/:name/run` streams the execution as SSE:

| Event | Payload |
| --- | --- |
| `run_started` | `{run_id}` (first frame; address for the approvals endpoints) |
| `node_started` | `{node_id, node_type}` |
| `node_awaiting_approval` | `{node_id, agent, preview}` — a v2 `tool.*` node is parked (see above) |
| `node_output` | `{node_id, text, meta}` (text capped at `max_node_output_bytes`) |
| `node_skipped` | `{node_id, reason}` (an `on_error: "skip"` upstream failure) |
| `node_error` | `{node_id, error}` |
| `run_finished` | `{outputs: {node_id: {text, meta}}, warnings}` (`truncated: true` when the result exceeded `max_run_result_bytes`) |
| `run_failed` | `{error}` |

The stream ends with a terminal `data: [DONE]` frame. The persisted run
id is available from the run history, not from the SSE payload.

The editor lights each node card up as it runs (pending → running →
done/failed), animates the edges in the direction of the data, and
lists the steps in a drawer; the final `output.text` node renders as
markdown with "copy" / "send as chat message" actions.

Every run is persisted in `blueprint_runs` (status, inputs, capped
result JSON, error, timestamps), pruned to `max_runs_per_blueprint`
per blueprint. Concurrency is bounded by `max_concurrent_runs_per_user`
slots per user plus a wall-clock `max_run_seconds` timeout around the
whole DAG.

Inside one run the DAG executes in dependency **waves**: a node only
starts once every node it depends on has finished, and the independent
nodes of a wave run concurrently, up to `max_parallel_nodes` (default
4; `1` restores a strictly sequential walk). `tool.*` nodes stay
sequential because they announce a parked approval before blocking on
the human decision. Event order within a wave is therefore not
deterministic — the run view renders each step as it arrives — while
per-node results are.

Run history: `GET /api/blueprints/:name/runs` (newest first),
`GET /api/blueprints/:name/runs/:run_id` (one run incl. capped result),
`DELETE /api/blueprints/:name/runs/:run_id`.

Run diff (plan 1797854580000 phases 1 + 3): when the run has a sandbox
attached (`blueprint_runs.sandbox_id`, the baseline migration),
`GET /api/blueprints/:name/runs/:run_id/diff?repo=<dest>&base=<ref>&format=json|patch`
returns the read-only diff of the run's **worktree** when it has one
(base defaults to the merge-base with the clone's HEAD), else of the
sandbox's cloned repo working tree (`repo` optional when the sandbox
holds a single clone, else 400 with the list; run without sandbox →
400). Same JSON shape, caps and `format=patch` download as
`GET /api/sandboxes/:id/repos/:dest/diff` (see
`docs/integrations/sandboxes.md`). The run drawer shows it in its Diff
section with a "Download patch" button.

Run isolation (plan 1797854580000 phase 3, H3): when the run's sandbox
holds git clones, the run executes in a per-run **worktree**
`<sandbox_root>/runs/<run_id>` on a local branch `nagent/run-<run_id>`
(single clone, else the clone whose dest names an input override). The
run row records it in `blueprint_runs.worktree` (the baseline migration) and
the run JSON exposes `worktree` + `isolated: true`; a sandbox without a
git clone (or a failed worktree creation) runs directly in the sandbox
root with `isolated: false`. Worktrees are removed when the run is
deleted, when `prune_runs` evicts the row, or manually via the
Sandboxes tab (see `docs/integrations/sandboxes.md`). Worktree
add/remove are server-side local git calls only — never a remote verb,
never a credential — and the branch stays local: the product invariant
"the agent never pushes, PRs are always draft" is unchanged.

Run checks + CI (plan 1797854580000 phase 4, H4): the run JSON carries
a `checks` array with the exit code of every `tool.local_exec` node
output, and
`GET /api/blueprints/:name/runs/:run_id/ci?repo=&sha=&refresh=` returns
the CI summary of the run's head sha (the worktree HEAD when there is
one): `{repo, sha, conclusion, detail, url, jobs: [{name, conclusion,
url, log_excerpt}]}` — a pure pass-through to the GitHub API at request
time (no CI state is stored server-side; the only cache is the existing
SHA-keyed GitHub response cache); job-log excerpts are capped at 4 KiB
and token-scrubbed (AGENTS.md §6). Tasks accept a `require_green_ci`
flag (the baseline migration, exposed in the task JSON): when it is set, the
runtime withholds the task's HL2 scoped grants (below) — the head
branch is not human-pushed yet at approval time, so CI cannot be
verified and gated calls fail closed to the human. Informational in
v1; approvals stay human.

Checkpoint UI (HL5, consolidated plan §2.3): the run drawer surfaces
the whole checkpoint loop — the live run's **diff preview** now loads
as soon as the run finishes (not only when a stored run is reopened),
the run's **`checks`** summary (each `tool.local_exec` node's exit
code, passed/failed) renders under the output, a **Check CI** button
fetches the run's CI conclusion + job list on demand, and a stored or
async run's **parked approvals** are listed with one-click Approve /
Deny (decided through the per-blueprint approvals endpoint, then the
list refreshes) — so a headless run that parked on `github_create_pr`
can be approved from the run view without keeping the SSE stream open.
Run lifecycle (start, finished ok/failed) is logged with the `run_id`
and counted on the public `/metrics` endpoint (HL3; see
`docs/architecture.md`).

## Tasks and the `/name` command

A **task** is a row in `tasks`: a slug `name` (the `/name` handle)
pointing at one blueprint. The **Tasks** tab lists the caller's tasks
with Run (opens the referenced blueprint's editor in run mode), Edit
blueprint, and Delete; "New task" = pick a name + an existing blueprint.
The chat composer's slash menu is fed by `GET /api/tasks`; typing
`/name` opens the referenced blueprint's run view. `POST
/api/tasks/:name/run` executes the task's blueprint over SSE (the same
run surface as a manual run; `?async=1` parks it on a background slot).

### HL2 scoped grants (P0-1 infrastructure, dormant in v1)

`tool_permissions` rows carry an optional `task_id` + `arg_pattern`
(migration `0006`): a row with a `task_id` is a **scoped grant** — it
would auto-approve one tool for that task's runs only, never a session
(L3) or permanent override. Operator decision 2026-12-16: PR creation
stays a **blueprint output node** (the terminal `github_create_pr`,
`draft: true` hardcoded) and remains human-gated — there is no task
toggle. No product surface creates scoped grants in v1; the machinery
(grant/revoke/has with `arg_pattern` exact-`key=value` matching, the
runtime check in the blueprint runtime, the `decided_by =
"scoped_grant"` audit row on the run's approvals surface, the
`require_green_ci` fail-closed withhold, and the task-delete cascade)
is the foundation the schedule autonomy levels (l3) and the factory
board (HL11) wire into. Scoped grants never leak into the permanent
"Toujours autoriser" surface the chat tool loop consumes (`list()` /
`has()` filter `task_id IS NULL`). The absolute invariants never move:
the PR stays `draft: true`, the agent never merges, and the `head`
branch must be human-pushed before the PR can exist.

## Shipped templates (daily brief)

Blueprints are per-user rows, so a template the binary "ships" is a
reference graph embedded with `include_str!` plus an install route. The
L2 daily proactive brief (plan `1797365547598`, consolidated §3.5) is
the first shipped template, `daily-brief`:

- **Graph** — five `input.*` sources (`input.email_inbox`,
  `input.caldav_today`, `input.github_notifications`,
  `input.reminders`, `input.weather`, every one `on_error: "skip"`) →
  one `llm.prompt` digest node (untrusted-fence system prompt, five
  ports) → `output.text`.
- **Model** — the digest node's `model` field **is** the brief's LLM,
  and blueprints never depend on the instance provider: a full
  `provider/model` id resolves as-is (the caller's per-user providers
  included), and a bare id is resolved **against the caller's enabled
  per-user providers** whenever the internal provider is off
  (`[llm].enabled = false` or a per-user override) — exactly one
  provider offering the model yields its full id, several yield an
  ambiguity error listing them, none falls through to the usual
  resolution error (which names your providers as the fix). The model
  lists are fetched best-effort (degrading to each provider's
  `default_model`, same contract as the `/api/features` groups). The
  shipped graph carries a `__instance_default__` placeholder that
  `GET /api/blueprints/templates` and the install route resolve to the
  instance's `[llm].default_model` (sourced from the config, not the
  runtime proxy); install refuses with 400 when no default model is
  set. The installed row therefore holds a concrete model like any
  user blueprint — **change it in the blueprint editor**: the
  `llm.prompt` node's model combobox is fed by `/api/features`'
  `llm_model_groups`, which lists the internal models (when
  `[llm].enabled`) **and** the caller's enabled per-user providers
  with their `provider/model` full ids. The combobox is the same
  `ModelCombo` component as the chat's model picker (operator
  directive 2026-12-17: one selector, no divergent copies) — including
  the per-model reasoning chevron, which here writes the node's
  `reasoning_level` cfg instead of the chat's per-model preference.
  The inspector warns under the
  field only when a bare id is offered by none of the listed providers
  and no internal group exists.
- **Install** — `POST /api/blueprints/templates/daily-brief/install`
  materializes the blueprint **and** a `daily-brief` task for the
  caller (201); 409 when either name exists (edit/duplicate instead);
  404 for an unknown template. The Blueprints tab lists shipped
  templates with an Install button.
- **Scheduling** — install does **not** create a schedule. Open the
  **Tasks** tab, schedule `daily-brief` (cron is evaluated in **UTC**),
  and each fired run posts its digest into the most recent chat session
  (`report = "chat_session"`) and broadcasts a `schedule_report` push
  (see [`docs/scheduler.md`](scheduler.md)).
- **Customize** — set the weather `location` (and any `input.*` field)
  via `PUT /api/tasks/daily-brief` `params`
  (`{"weather": {"location": "Paris"}}`); duplicate + edit the graph for
  deeper changes. Sources need their vault credentials configured
  (`email_imap`, `caldav`, `github`); a source whose integration is
  missing is skipped, not fatal.

The email channel stays out of v1 — consolidated §7-21 (chat bubble vs
email) is an open operator decision; the recommended chat-bubble channel
ships.

## HTTP API

All routes sit on the auth-protected subtree (session auth + CSRF;
mutating calls re-check CSRF). Cross-user access answers 404; a
duplicate name answers 409.

```
GET    /api/blueprints                          → {data: [blueprint…], count}
POST   /api/blueprints                          → create {name, description, graph, skills?} → 201
GET    /api/blueprints/:name                    → one blueprint (graph included)
PUT    /api/blueprints/:name                    → replace (re-validates the graph)
DELETE /api/blueprints/:name                    → 204
POST   /api/blueprints/:name/duplicate          → {name} → 201
GET    /api/blueprints/meta/node-types          → palette descriptors
GET    /api/blueprints/templates                → {data: [{name, description, graph}], count} — shipped templates
POST   /api/blueprints/templates/:name/install  → materialize a template as the caller's blueprint + task → 201 (409 if either name exists, 400 if `[llm].default_model` is unset)
POST   /api/blueprints/:name/run                → SSE run stream, body {"inputs": {node_id: text}} ("async_mode": true → 202 JSON)
GET    /api/blueprints/:name/runs               → run history
GET    /api/blueprints/:name/runs/:run_id       → one run
DELETE /api/blueprints/:name/runs/:run_id       → delete one run (cascades its events + artifacts)
GET    /api/blueprints/:name/runs/:run_id/diff  → read-only diff of the run's repo (?repo=&base=&format=json|patch)
GET    /api/blueprints/:name/runs/:run_id/ci    → CI summary of the run's head sha (?repo=&sha=&refresh=)
GET    /api/blueprints/:name/runs/:run_id/approvals            → parked tool approvals of the run
POST   /api/blueprints/:name/runs/:run_id/approvals/:id       → decide one ({decision})

GET    /api/tasks                               → {data: [{name, blueprint, …}], count}
POST   /api/tasks                               → {name, blueprint} → 201
PUT    /api/tasks/:name                         → rename / re-point blueprint
DELETE /api/tasks/:name                         → 204 (the blueprint itself is untouched)
GET    /api/tasks/:name/blueprint               → the referenced blueprint

GET    /api/runs/:run_id                        → run row + events_count + artifacts + pending_approvals
GET    /api/runs/:run_id/events?after=<seq>&limit=<n>  → persisted run events (poll; default limit 200, max 1000)
GET    /api/runs/:run_id/artifacts              → artifact metadata list
GET    /api/runs/:run_id/artifacts/:name        → download one artifact (stored content type)
GET    /api/runs/:run_id/approvals              → parked approvals of the run
POST   /api/runs/:run_id/approvals/:id          → decide one ({decision})
```

Runbook attachments (`skills`, consolidated plan §2.4 / P0-1): a
blueprint can reference several of the caller's skills — the runbooks
that document how to drive the graph, so they travel with the graph
they belong to (migration `0005`, `blueprints.skills`, a JSON array of
slugs). `POST` / `PUT /api/blueprints` accept an optional `skills`
list; every entry must be a valid skill slug that exists for the
caller, otherwise `400` (skills are invisible across users, so a
foreign name is a plain "not found" — the whole save is rejected,
nothing is attached). Entries are trimmed, duplicates dropped, order
preserved, and capped at 32. An empty list or an absent field detaches
all runbooks. The list is returned on the blueprint JSON and copied on
duplicate. Deleting a referenced skill later leaves the reference
dangling until the next save of that blueprint, which re-validates it.
Skills are not part of the settings export, so the attachments are
instance-local.

Async runs + run log (plan 1797854400000, H6): with `"async_mode": true`
in the body or `?async=1` on the POST, `POST /api/blueprints/:name/run`
(and `POST /api/tasks/:name/run`) answers `202` with
`{run_id, status, events_url}` on a **background** slot instead of
holding the SSE stream open; the SSE default is unchanged. Every run
event is dual-written to `run_events` (the baseline migration, per-run
monotonic `seq`, capped at `max_events_per_run`) and the run outcome to
`run_artifacts` (`result.json` / `error.txt`, capped at
`max_artifact_bytes`), so any external client can poll
`GET /api/runs/:run_id/events?after=<seq>` and decide parked approvals
without knowing the blueprint name. Persistence failure is logged and
never fails the run; events and artifacts share the run row's lifecycle
(delete/prune cascade).

A blueprint `name` (and a task `name`) is a slug:
`[a-z0-9][a-z0-9-_]{0,40}`.

Audit rows (`blueprint_create_ok` / `_update_ok` / `_delete_ok` /
`_duplicate_ok`, `blueprint_template_install`, `blueprint_run_ok` /
`blueprint_run_failed`, `task_*_ok`) record names and statuses only —
never graph bodies, run outputs or credentials (AGENTS.md §6). Run
outputs can contain PR or story content, so they live only in the capped
`result` column, never in logs or error bodies.

## Configuration

`[blueprints]` in the config file (see
[`docs/examples/config.toml.example`](examples/config.toml.example));
env vars always win over TOML:

| TOML key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `enabled` | `BLUEPRINTS_ENABLED` | `true` (auth on) | kill switch: no routes, no state |
| `max_nodes` | `BLUEPRINTS_MAX_NODES` | 64 | per-blueprint node cap |
| `max_graph_bytes` | `BLUEPRINTS_MAX_GRAPH_BYTES` | 262144 | stored graph JSON cap |
| `max_template_bytes` | `BLUEPRINTS_MAX_TEMPLATE_BYTES` | 16384 | per `llm.prompt` template cap |
| `max_text_bytes` | `BLUEPRINTS_MAX_TEXT_BYTES` | 65536 | per `input.text` cap (also the run-input override cap) |
| `max_node_output_bytes` | `BLUEPRINTS_MAX_NODE_OUTPUT_BYTES` | 262144 | per-node output truncation |
| `max_run_result_bytes` | `BLUEPRINTS_MAX_RUN_RESULT_BYTES` | 1048576 | stored run result cap |
| `max_run_seconds` | `BLUEPRINTS_MAX_RUN_SECONDS` | 300 | wall-clock cap per run |
| `max_concurrent_runs_per_user` | `BLUEPRINTS_MAX_CONCURRENT_RUNS` | 2 | per-user run slots |
| `max_runs_per_blueprint` | `BLUEPRINTS_MAX_RUNS_PER_BLUEPRINT` | 50 | run history pruning |
| `tool_agents` | `BLUEPRINTS_TOOL_AGENTS` (comma-separated) | `["local_list_files", "local_read_file", "github_*", "email_*", "caldav_*", "shortcut_*"]` | v2 `tool.<agent>` node allowlist; exact names or `prefix_*`. Default covers the reference blueprints' integrations; consent is still per-call (parked approvals), and `local_exec` / sandboxed writes / MCP stay opt-in |

## Settings export / import

Blueprints and tasks are part of the password-gated settings export
(`POST /api/me/settings/export`). The export file is version **3**
(`kind: "nagent-settings-export"`); version 2 files (which carried a
`prompts` section) are refused at import because the saved-prompts
system no longer exists.

```json
{
  "app": "nagent",
  "kind": "nagent-settings-export",
  "version": 3,
  "exported_at": "…",
  "preferences": { "…": "…" },
  "integrations": { "service_id": { "field": "plaintext" } },
  "localStorage": { "nagent.chat.model": "…" },
  "blueprints": [
    { "name": "pr-review", "description": "Review a PR",
      "graph": { "version": 1, "nodes": [ … ], "edges": [ … ] } }
  ],
  "tasks": [
    { "name": "review", "blueprint": "pr-review" }
  ]
}
```

On import the client sanitises each entry (slug names, description ≤
512 chars, graph object ≤ `max_graph_bytes`), then creates each
blueprint (`POST /api/blueprints`, falling back to `PUT` on 409) and
each task (`POST /api/tasks`, falling back to `PUT` on 409) — blueprints
first, because a task references its blueprint by name. A task whose
blueprint was refused answers 404 and is counted as refused. The
`integrations` section still contains vault credentials in clear text
(the deliberate migration path); they are re-encrypted into this
instance's vault on import.

## Limits (non-goals)

No cycles or loops, no cross-user sharing, no fan-in join node (several
named ports can feed one prompt template), one edge per input port, and
no token streaming inside a node (the run view shows the node result
when done). v2 ships `tool.<agent>` nodes (above) but no MCP-proxied
tools as graph nodes yet, and parked approvals have no push channel —
the run view and the approvals list are pull-based (server has no WS).

Cron-scheduled runs of **tasks** live in the scheduler subsystem, not
here — see [`docs/scheduler.md`](scheduler.md). A schedule binds to a
task (which carries its `params`), and the run rows it produces carry
`source = "schedule"` in the shared `blueprint_runs` history.
