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
saved-prompts system: migration `0020` creates the `blueprints`,
`tasks` and `blueprint_runs` tables and drops `saved_prompts` along with
its `/api/prompts*` routes.

Blueprints are per-user, so the whole subsystem is mounted only when
`auth.enabled = true` and a credentials key is configured
(`[auth.credentials].key`); with `[blueprints].enabled = false`
(`BLUEPRINTS_ENABLED=false`) the `/api/blueprints*` and `/api/tasks*`
routes are not registered at all.

## Node types (v1)

v1 ships exactly five node types. `GET /api/blueprints/meta/node-types`
returns the descriptors (the editor palette is built from it).

| Type | Category | Input ports | Output `out` | Config |
| --- | --- | --- | --- | --- |
| `input.text` | input | none | yes | `text` — constant text; overridable per run via `inputs[node_id]`, capped by `max_text_bytes`. These nodes are the blueprint's input parameters, i.e. what a task fills in |
| `input.github_pr` | input | none | yes | `repo` (`owner/repo`), `number` (positive int or `"latest"`), `account?` (named GitHub account, default `default`), `mode`: `detail` \| `diff` \| `files` \| `commits` \| `comments` \| `reviews` \| `ci` |
| `input.shortcut_story` | input | none | yes | `mode`: `detail` \| `comments` \| `search`; `id?` (detail/comments), `query?` + `limit?` (search, clamped 1–100, default 10) |
| `llm.prompt` | llm | `input` (primary; any named port works) | yes | `model` — a `provider/model` full id (bare id = `internal`), resolved like the chat proxy; `system?`, `template` with `{{port}}` placeholders, `temperature?`, `max_tokens?`, `on_error`: `stop` (default) \| `skip` |
| `output.text` | output | `in` | no | `format`: `text` (default) \| `markdown` |

The two external input nodes resolve the caller's vault credentials
exactly like the pure-API dashboard endpoints and call the same
`nagent-github` / `nagent-shortcut` helpers, with the same allowlists,
two-tier cache and per-account rate-limit tracking. Their outputs are
capped per node.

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

## Running a blueprint

Runs launch from the editor's **▶ Run** only. Run mode first shows one
labeled field per `input.text` node (label = node `name`, default =
node config `text`); submitted values go to the run endpoint as
`{"inputs": {node_id: text}}`.

`POST /api/blueprints/:name/run` streams the execution as SSE:

| Event | Payload |
| --- | --- |
| `node_started` | `{node_id, node_type}` |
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

Run history: `GET /api/blueprints/:name/runs` (newest first),
`GET /api/blueprints/:name/runs/:run_id` (one run incl. capped result),
`DELETE /api/blueprints/:name/runs/:run_id`.

## Tasks and the `/name` command

A **task** is a row in `tasks`: a slug `name` (the `/name` handle)
pointing at one blueprint. The **Tasks** tab lists the caller's tasks
with Run (opens the referenced blueprint's editor in run mode), Edit
blueprint, and Delete; "New task" = pick a name + an existing blueprint.
The chat composer's slash menu is fed by `GET /api/tasks`; typing
`/name` opens the referenced blueprint's run view. There is no
server-side task execution path — a task is only a named pointer.

## HTTP API

All routes sit on the auth-protected subtree (session auth + CSRF;
mutating calls re-check CSRF). Cross-user access answers 404; a
duplicate name answers 409.

```
GET    /api/blueprints                          → {data: [blueprint…], count}
POST   /api/blueprints                          → create {name, description, graph} → 201
GET    /api/blueprints/:name                    → one blueprint (graph included)
PUT    /api/blueprints/:name                    → replace (re-validates the graph)
DELETE /api/blueprints/:name                    → 204
POST   /api/blueprints/:name/duplicate          → {name} → 201
GET    /api/blueprints/meta/node-types          → palette descriptors
POST   /api/blueprints/:name/run                → SSE run stream, body {"inputs": {node_id: text}}
GET    /api/blueprints/:name/runs               → run history
GET    /api/blueprints/:name/runs/:run_id       → one run
DELETE /api/blueprints/:name/runs/:run_id       → delete one run

GET    /api/tasks                               → {data: [{name, blueprint, …}], count}
POST   /api/tasks                               → {name, blueprint} → 201
PUT    /api/tasks/:name                         → rename / re-point blueprint
DELETE /api/tasks/:name                         → 204 (the blueprint itself is untouched)
GET    /api/tasks/:name/blueprint               → the referenced blueprint
```

A blueprint `name` (and a task `name`) is a slug:
`[a-z0-9][a-z0-9-_]{0,40}`.

Audit rows (`blueprint_create_ok` / `_update_ok` / `_delete_ok` /
`_duplicate_ok`, `blueprint_run_ok` / `blueprint_run_failed`,
`task_*_ok`) record names and statuses only — never graph bodies, run
outputs or credentials (AGENTS.md §6). Run outputs can contain PR or
story content, so they live only in the capped `result` column, never
in logs or error bodies.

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

## v1 limits (non-goals)

No tool-output nodes (`tool.<agent>` with the approval pause — planned
for v2), no cycles or loops, no cross-user sharing,
no code-exec nodes, no fan-in join node (several named ports can feed
one prompt template), one edge per input port, and no token streaming
inside a prompt node (the run view shows the node result when done).

Cron-scheduled runs of **tasks** live in the scheduler subsystem, not
here — see [`docs/scheduler.md`](scheduler.md). A schedule binds to a
task (which carries its `params`), and the run rows it produces carry
`source = "schedule"` in the shared `blueprint_runs` history.
