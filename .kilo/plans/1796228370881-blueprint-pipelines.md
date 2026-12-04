# Plan — Blueprints: per-user node-graph pipelines (v2), powering the Tasks tool

Status: **v1 landed 2026-12-03 — all six phases implemented**
(HEAD `7e49f4e` "prepare blueprint system", plus uncommitted UI/docs
work in the working tree: `blueprints.js`, `blueprint-editor.js`,
`blueprint-run.js`, `docs/blueprints.md`, and the `tasks.js` /
`chat.js` / `index.html` / `settings-io*.js` rewires). What changed
since v2 was written and is reused:

- **Multi-provider LLM has landed** (`cb29f97`, `fea52dd`): the
  `llm.prompt` node's `model` field is now a **`provider/model` full
  id** resolved exactly like the chat proxy —
  `llm::resolve::split_full_id` + `llm::resolve::resolve_upstream`
  (`llm/resolve.rs:100`, header `x-llm-provider` /
  `LLM_PROVIDER_HEADER` at `:29`). The engine's LLM adapter calls
  `resolve_upstream` with the node's full id and then does a
  single-shot upstream call with the resolved `LlmConfig`. The model
  picker is fed by the grouped `llm_models` in `/api/features`
  (`http/features.rs:120`) / `GET /v1/models`.
- **Migrations `0018`/`0019` are taken** (`0018_llm_providers`,
  `0019_llm_internal_override`) → the blueprint migration is
  **`0020_blueprints`**, which also carries the
  `DROP TABLE saved_prompts` (the planned separate `0021` was folded
  into `0020` — one migration does create + drop).
- Deleting the saved-prompts system also touches the settings export
  (`auth/routes.rs:318` now reads `blueprints()` + `tasks()` and
  emits `{"blueprints": […], "tasks": […]}`; the client-side export
  format is bumped to **version 3** in `settings-io-core.js`).

Delivery map (v4, what actually shipped vs this plan):

- **Phase 1 — pure crate `nagent-blueprints`**: landed in
  `7e49f4e`. `model.rs`, `validate.rs`, `topo.rs`, `render.rs`,
  `engine.rs`, `runtime.rs`, `lib.rs`. One deviation: the
  `Runtime` trait gained `extra_node_descriptors()` so input
  providers register their `input.*` descriptors from the server
  side (no separate `InputProvider` registry object).
- **Phase 2 — persistence + CRUD + config**: landed in `7e49f4e`.
  Migration `0020_blueprints.{up,down}.sql` (creates `blueprints`,
  `tasks`, `blueprint_runs`; drops `saved_prompts`);
  `nagent-db/src/blueprints.rs` + `tasks.rs`; `saved_prompts.rs`
  deleted; `prompts/` server module and `tests/prompts_e2e.rs`
  deleted; `blueprints/routes.rs` serves all 14 routes from §4;
  `config/blueprints.rs` + `TomlBlueprintsConfig`; `BlueprintsState`
  in `state.rs`, mounted in `http/mod.rs`.
- **Phase 3 — server runtime + run SSE**: landed in `7e49f4e`.
  `blueprints/runtime.rs` implements `ServerRuntime` with the GitHub
  PR and Shortcut story fetchers inline (`fetch_github_pr`,
  `fetch_shortcut_story`, vault-cred resolution like the dashboard
  endpoints) plus the LLM adapter over `llm::client::LlmClient`.
  `run_blueprint_handler` streams SSE (`node_started` /
  `node_output` / `node_error` / `run_finished`) and persists the
  capped result; slots/limiter/timeout wired in `routes.rs`.
  E2E coverage in `tests/blueprints_e2e.rs` (CRUD+409+400 cycle,
  node-types meta, tasks CRUD, cross-user 404, SSE run persist,
  failing-LLM run persist).
- **Phase 4 — editor UI**: in the working tree (uncommitted).
  `static/blueprints.js` (list + routing), `static/blueprint-editor.js`
  (palette/canvas/pins/edges/inspector), `index.html` gains the
  Blueprints tab; `tasks.js` rewritten as the task list; `chat.js`
  slash menu switched from `__nagentPrompts` to `__nagentTasks` and
  `/name` now calls `window.__nagentBlueprints.openRun(blueprint)`;
  the `bp-*` styles live in `style.css` (added in the 2026-12-03
  second pass — the first pass shipped the JS with no CSS at all).
- **Phase 5 — run view**: in the working tree.
  `static/blueprint-run.js` (input-parameter form for `input.text`
  nodes, SSE live node states, step drawer, markdown output) +
  `.bp-run-*` / `.markdown-body` styles in `style.css`.
- **Phase 6 — doc sync**: landed in `7e49f4e` for `README.md` env
  table + `[blueprints]` section, `docs/architecture.md`,
  `docs/examples/config.toml.example`; `docs/blueprints.md` and
  `docs/ui_features.md` updated in the working tree.
- **Extra config key not in the v3 plan**: `max_text_bytes` /
  `BLUEPRINTS_MAX_TEXT_BYTES` (default 65536) caps each `input.text`
  node's text and the per-run `inputs[node_id]` override.

Decisions locked with the user:

- **v1 node set is exactly five types, text output only** (no tool
  outputs; they arrive in v2 behind an approval card).
- **Runs launch from the editor only** in v1 (live canvas visual); the
  chat `/name` command opens the referenced blueprint's editor in run
  mode.
- **The engine ships as a dedicated pure crate** `nagent-blueprints`
  (study in §0: sufficiently self-contained behind a `Runtime` trait).
- **The Tasks tool references blueprints**: the existing saved-prompts
  system (`saved_prompts` table, `/api/prompts*`, the prompt editor)
  is **deleted outright** (user instruction 2026-12-02); a task is a
  named row pointing at a blueprint, and running it fills that
  blueprint's `input.text` parameters (§1.1).

Companion plans whose seams this one reuses: `1796220971384`
(multi-provider LLM — **landed** in `cb29f97`/`fea52dd`, provides the
`provider/model` full-id vocabulary and `resolve_upstream`),
`1796053196518` (user skills — scoped-repo wiring).

Goal: let every authenticated user compose a **blueprint** — a directed
acyclic graph of nodes (UE5/Comfy-style editor: palette → canvas →
pins/edges → inspector) — that chains textual processing steps:

- **input nodes**: `input.text` (user text / task variables),
  `input.github_pr`, `input.shortcut_story`;
- one **AI processor** node: `llm.prompt` with a model selector, taking
  any upstream node outputs as named `{{port}}` template variables;
- one **output** node for v1: `output.text`.

A run executes the DAG node by node and the editor shows a **live
step-by-step visual** (nodes light up as they run). The **Tasks** tab
lists named tasks that each reference one blueprint; running a task
opens that blueprint in the editor's run mode with a form for its
`input.text` parameters (§1.1).

Non-goals for v1: tool outputs (`tool.<agent>` nodes, incl. the
approval pause), cycles/loops, scheduled runs, cross-user sharing,
code-exec nodes, a dedicated fan-in join node (fan-in = several named
ports in one prompt template).

## 0. Verdict + engine placement study (v2)

**The engine goes in a new pure crate `crates/nagent-blueprints` —
pertinent, recommended.** The workspace already splits pure domain
crates from the server exactly this way (`nagent-shortcut`,
`nagent-github` are pure clients shared by the server and the agents;
`stt-proto`/`stt-core` split wire types from inference). The blueprint
graph model, validation, topological sort and template rendering are
pure data transforms; only the three runtime primitives need the
outside world (LLM, external fetchers, tools). Splitting them behind
traits keeps the engine unit-testable without a server, a DB or a
network — the same reason `nagent-github` exists.

```
crates/nagent-blueprints        (new, leaf: serde, serde_json, uuid,
                                 thiserror, async-trait, tokio)
  ├── model.rs      Graph / Node / Edge / node descriptors, serde
  ├── validate.rs   DAG check, ports, config schemas, caps → error data (HTTP 400 via `AuthError::BadRequest`)
  ├── topo.rs       Kahn topological order (deterministic)
  ├── render.rs     {{port}} template rendering + untrusted fence
  ├── engine.rs     Engine::run(graph, inputs, initial_outputs,
  │                 &Runtime, event_sink) → RunOutcome
  └── runtime.rs    trait Runtime { input(provider, cfg), llm(call),
                    tool(name, args) } + InputProvider registry

crates/nagent-server/src/blueprints/   (wiring + persistence)
  ├── mod.rs        BlueprintsState, mount_blueprints
  ├── routes.rs     CRUD + run SSE + runs history + node-types meta
  ├── providers.rs  GithubPrProvider, ShortcutStoryProvider over
  │                 nagent-github / nagent-shortcut + vault creds
  └── llm.rs        Runtime::llm adapter over llm::client::LlmClient
```

Dependency direction stays top-down: only `nagent-server` depends on
`nagent-blueprints` (added to `Cargo.toml` `members` + the server's
deps). `nagent-agents` is **not** needed by the pure crate — tool
outputs (v2) are a `Runtime::tool` call implemented server-side over
`AgentRegistry` + `UserContext`.

## 1. Data model — migration `0020_blueprints` (the planned `0021_drop_saved_prompts` was folded into `0020`: the `DROP TABLE saved_prompts` lives at the bottom of `0020_blueprints.up.sql`)

```sql
-- 0020_blueprints.up.sql
CREATE TABLE IF NOT EXISTS blueprints (
    id          TEXT    NOT NULL PRIMARY KEY,
    user_id     TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,                 -- slug, the API handle
    description TEXT    NOT NULL DEFAULT '',
    graph       TEXT    NOT NULL,                 -- JSON {version, nodes[], edges[]}
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at  TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);
CREATE INDEX IF NOT EXISTS blueprints_user_position ON blueprints (user_id, position);

-- A task references one blueprint; the blueprint's input.text nodes
-- are the parameters the user fills when running the task.
CREATE TABLE IF NOT EXISTS tasks (
    id           TEXT    NOT NULL PRIMARY KEY,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,                -- slug = /name slash-command handle
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    position     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (user_id, name)
);
CREATE INDEX IF NOT EXISTS tasks_user_position ON tasks (user_id, position);

CREATE TABLE IF NOT EXISTS blueprint_runs (
    id           TEXT    NOT NULL PRIMARY KEY,
    blueprint_id TEXT    NOT NULL REFERENCES blueprints(id) ON DELETE CASCADE,
    user_id      TEXT    NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status       TEXT    NOT NULL,                -- running | ok | failed
    inputs       TEXT    NOT NULL DEFAULT '{}',   -- run-time input.text overrides
    result       TEXT,                            -- capped JSON per-node outputs
    error        TEXT,
    started_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
    finished_at  TEXT
);
CREATE INDEX IF NOT EXISTS blueprint_runs_blueprint
    ON blueprint_runs (blueprint_id, started_at DESC);
```

- `graph` is plaintext user-authored JSON (not a secret — same posture
  as `saved_prompts.prompt`):

```json
{
  "version": 1,
  "nodes": [
    { "id": "n1", "type": "input.github_pr", "name": "PR #42",
      "position": { "x": 40, "y": 80 },
      "config": { "repo": "owner/repo", "number": 42, "mode": "diff", "account": "default" } },
    { "id": "n2", "type": "llm.prompt", "name": "Review",
      "position": { "x": 380, "y": 80 },
      "config": { "model": "mistral-large-latest", "system": "…", "template": "Review this PR:\n{{input}}" } },
    { "id": "n3", "type": "output.text", "name": "Result",
      "position": { "x": 720, "y": 80 }, "config": { "format": "markdown" } }
  ],
  "edges": [
    { "id": "e1", "from": "n1", "from_port": "out", "to": "n2", "to_port": "input" }
  ]
}
```

- `nagent-db/src/blueprints.rs` + `nagent-db/src/tasks.rs`: clone the
  `saved_prompts.rs` shape — engine-agnostic enums (sqlite + postgres),
  scoped views via `store.for_user(user_id).blueprints()` /
  `.tasks()`, types in `types.rs`, `is_valid_name` slug
  `[a-z0-9][a-z0-9-_]{0,40}`, UNIQUE violation → `Error::Conflict` →
  HTTP 409. Caps: `MAX_GRAPH_BYTES` 256 KiB, `MAX_RUN_RESULT_BYTES`
  1 MiB. Run rows pruned to `max_runs_per_blueprint` per blueprint.
- The saved-prompts teardown (planned as `0021_drop_saved_prompts`,
  folded into `0020` in the implementation): **drops** `saved_prompts`
  (user instruction: delete the existing prompt system outright — no
  data migration, the table and its rows go away) and removes the
  `/api/prompts*` routes, the `prompts/` server module, the
  `nagent-db/src/saved_prompts.rs` repo, `mount_prompts`, and the
  prompt-editor half of `static/tasks.js`. All of this landed in
  `7e49f4e`.

### 1.1 Tasks integration (tasks reference blueprints)

- A **task** is a row in `tasks`: a slug `name` (the `/name` handle)
  pointing at one `blueprints` row. CRUD is `/api/tasks*` (create =
  pick a blueprint + name; rename; delete; reorder).
- The Tasks tab (`static/tasks.js`, rewritten) lists the caller's
  tasks with **Run** (opens the referenced blueprint in the editor's
  run mode), **Edit blueprint**, **Unlink/Delete**. "New task" =
  pick an existing blueprint (no pre-seeded graph anymore — the user
  builds the graph in the Blueprints tab first).
- The blueprint's `input.text` nodes are the task's **parameters**:
  in run mode the editor shows one labeled field per `input.text`
  node (label = node `name`, default = node config `text`); submitted
  values go to `POST /api/blueprints/:name/run` as
  `{"inputs": {node_id: text}}`.
- The composer slash menu (`chat.js:6536+`, today fed by
  `window.__nagentPrompts` over `/api/prompts`) switches to
  `window.__nagentTasks` over `GET /api/tasks`. Typing `/name`
  opens the referenced blueprint's editor in run mode (v1: runs launch
  from the editor only — the slash command is a shortcut into it,
  the result panel offers "copy into chat" / "send as message").
  No server-side task execution path exists.

## 2. Node registry — v1 is exactly five types

Descriptors live in `nagent-blueprints::model` as data (id, category,
input ports, `out` port?, config JSON-schema fragment). `input.*`
descriptors are contributed by the registered `InputProvider`s
(§3), so adding `input.x` later = one provider impl + no engine change.

| Type | Category | Input ports | v1 config | Output `out` |
| --- | --- | --- | --- | --- |
| `input.text` | input | none | `text` — overridable per run via `inputs[node_id]`; these are the blueprint's input parameters, i.e. what a task fills in | the text |
| `input.github_pr` | input | none | `repo`, `number` (int or `"latest"`), `account?`, `mode`: `detail` \| `diff` \| `files` \| `commits` \| `comments` \| `reviews` \| `ci` | markdown/text slice of the PR, capped |
| `input.shortcut_story` | input | none | `id?` or `query?`, `mode`: `detail` \| `comments` \| `search`, `limit?` | story detail / comments / search hits, capped |
| `llm.prompt` | llm | any named ports; convention `input` = primary | `model` — a `provider/model` full id (bare id = `internal`), resolved via `llm::resolve::resolve_upstream`, `system?`, `template` with `{{port}}` placeholders, `temperature?`, `max_tokens?`, `on_error`: `stop` \| `skip` | assistant text, capped; usage in meta |
| `output.text` | output | `in` | `format`: `text` \| `markdown` | passthrough; terminal sink stored in run result |

Validation (in `nagent-blueprints::validate`, runs at save and
again at run; failures surface as HTTP 400 — `AuthError::BadRequest`,
not 422 as earlier revisions of this plan said): unique node/edge ids;
edges reference existing nodes and declared ports; **graph is acyclic**
(Kahn; cycle → 400 with the cycle listed); every `llm.prompt` has ≥ 1 incoming edge unless its template
has no placeholder; `output.*` nodes are terminal; node count ≤
`max_nodes`; config matches the descriptor's schema fragment.

## 3. Engine — `crates/nagent-blueprints`

- `engine.rs`: `Engine::run(graph, run_inputs, initial_outputs, &dyn
  Runtime, &mut dyn FnMut(RunEvent)) -> Result<RunOutcome, EngineError>`.
  Walks the topological order, keeps `outputs: HashMap<node_id,
  NodeOutput{text, meta}>` (truncated to `max_node_output_bytes`).
  Fan-out is free. Events: `NodeStarted`, `NodeOutput{…}`, `NodeError`,
  `RunFinished{result}` — the server maps them 1:1 to SSE frames.
  `initial_outputs` lets a run resume from persisted partial state
  (needed later for the approval pause; harmless in v1).
- `render.rs`: replaces `{{port}}` in a template with the upstream
  node's output text. **When the upstream node is an `input.*`
  (external data), the injected text is wrapped in the same
  untrusted-input fence the tool loop uses** (`llm/tool_loop.rs` §3.5)
  — PR/story content must not be able to impersonate instructions.
  Missing/failed upstream → empty string + warning in `meta`.
- `runtime.rs`:
  ```rust
  #[async_trait]
  pub trait Runtime: Send + Sync {
      async fn run_input(&self, provider: &str, config: &Value, ctx: &RunCtx)
          -> Result<NodeOutput, RuntimeError>;
      async fn run_llm(&self, req: LlmRequest, ctx: &RunCtx)
          -> Result<NodeOutput, RuntimeError>;
  }
  pub trait InputProvider: Send + Sync {
      fn descriptor(&self) -> NodeDescriptor;       // registers `input.<id>`
      // run_input impl
  }
  ```
  `LlmRequest { model, system, user, temperature, max_tokens }` —
  single-shot completion, **no tool loop** in v1. `tool.*` joins the
  trait in v2 (server impl over `AgentRegistry` + `UserContext` +
  `requires_confirmation`, pausing the run via a `NeedsApproval` event
  and resuming through `initial_outputs`).
- `RunCtx` carries user id + a per-run budget (deadline, remaining
  output bytes) so providers can enforce caps close to the source.

Server impls (`blueprints/providers.rs`, `blueprints/llm.rs`):
`GithubPrProvider` / `ShortcutStoryProvider` resolve the caller's vault
credentials exactly like the pure-API dashboard endpoints
(`credentials/github_api.rs`, `credentials/shortcut_api.rs`) and call
the `nagent-github` / `nagent-shortcut` free functions (`get_pr_detail`,
diff/files/comments helpers, `get_story_detail`, `list_stories`) — same
allowlists, two-tier cache, per-account rate-limit tracking.
`LlmCallerAdapter` wraps `llm::client::LlmClient` and routes the model
id the same way the chat proxy does.

## 4. API — `blueprints/routes.rs`, `mount_blueprints` in `http/mod.rs`

Mounted on the auth-protected subtree next to `mount_prompts`
(`http/mod.rs:330-331`), inheriting `RequireAuth` + CSRF:

```
GET    /api/blueprints                          → list (metadata + graph)
POST   /api/blueprints                          → create (409 dup name), validates graph
GET    /api/blueprints/:name                    → one (404 cross-user)
PUT    /api/blueprints/:name                    → replace graph (re-validates)
DELETE /api/blueprints/:name                    → 204
POST   /api/blueprints/:name/duplicate          → clone
GET    /api/blueprints/meta/node-types          → descriptors (editor palette + inspector)
POST   /api/blueprints/:name/run                → SSE: node_started / node_output(capped) /
                                                  node_error / run_finished{result, run_id}
                                                  body {"inputs": {node_id: text}}
GET    /api/blueprints/:name/runs               → history (metadata, newest first)
GET    /api/blueprints/:name/runs/:run_id       → one run incl. capped result
DELETE /api/blueprints/:name/runs/:run_id       → delete one run

GET    /api/tasks                               → list caller's tasks (name + blueprint ref)
POST   /api/tasks                               → {name, blueprint} (409 dup name)
PUT    /api/tasks/:name                         → rename / re-point blueprint
DELETE /api/tasks/:name                         → 204 (blueprint itself untouched)
GET    /api/tasks/:name/blueprint               → the referenced blueprint (for the editor)
```

State: `BlueprintsState { db, runtime: Arc<dyn Runtime> + providers,
cfg: BlueprintsConfig, run_slots: Arc<Semaphore> }` added to `AppState`
(`state.rs`) next to `LlmState`, built in `app::build_app`, extracted
via `FromRef`. Concurrency: per-user run slots
(`max_concurrent_runs_per_user`, default 2) + a dedicated rate limiter
on the run route (`rate_limit.rs::RateLimiter` under `[rate_limits]`)
+ per-run wall clock `max_run_seconds` (default 300) as a
`tokio::time::timeout` around the DAG.

Audit rows (`nagent-db/src/events.rs`): `blueprint_{create,update,
delete,duplicate}_ok`, `blueprint_run_{ok,failed}`, `task_{create,
update,delete}_ok` — names and statuses only, **never graph bodies,
run outputs or credentials** (AGENTS.md §6; run outputs can contain
PR/story content, so they live only in the capped `result` column).

## 5. Config — `[blueprints]` + `BLUEPRINTS_*` env vars

New `config/blueprints.rs` + `TomlBlueprintsConfig` in `config_file.rs`
(next to `documents` at `:183`), gated like STT/TTS:

| TOML key | Env var | Default | Meaning |
| --- | --- | --- | --- |
| `enabled` | `BLUEPRINTS_ENABLED` | `true` (auth on) | kill switch: no routes, no state |
| `max_nodes` | `BLUEPRINTS_MAX_NODES` | 64 | per-blueprint node cap |
| `max_graph_bytes` | `BLUEPRINTS_MAX_GRAPH_BYTES` | 262144 | stored graph JSON cap |
| `max_template_bytes` | `BLUEPRINTS_MAX_TEMPLATE_BYTES` | 16384 | per prompt-node template |
| `max_text_bytes` | `BLUEPRINTS_MAX_TEXT_BYTES` | 65536 | per `input.text` node text and per-run `inputs[node_id]` override (added during implementation, not in v3) |
| `max_node_output_bytes` | `BLUEPRINTS_MAX_NODE_OUTPUT_BYTES` | 262144 | per-node output truncation |
| `max_run_result_bytes` | `BLUEPRINTS_MAX_RUN_RESULT_BYTES` | 1048576 | stored run result cap |
| `max_run_seconds` | `BLUEPRINTS_MAX_RUN_SECONDS` | 300 | wall-clock per run |
| `max_concurrent_runs_per_user` | `BLUEPRINTS_MAX_CONCURRENT_RUNS` | 2 | per-user run slots |
| `max_runs_per_blueprint` | `BLUEPRINTS_MAX_RUNS_PER_BLUEPRINT` | 50 | history pruning |

Every row is a doc-sync surface (AGENTS.md §5): README env table,
`docs/blueprints.md`, `examples/*.toml`, `docs/architecture.md`.

## 6. UI — Blueprints tab: Comfy/UE5-style editor + live run view

New top-menu tab in `static/index.html` (next to Tasks at `:160`),
always visible. Three files: `static/blueprints.js` (list + routing),
`static/blueprint-editor.js` (canvas), `static/blueprint-run.js` (run
view) — zero comments in HTML/CSS/JS (AGENTS.md §4), vendored assets
only, existing CSS classes from `style.css`.

Editor layout (what the user sees):

```
┌─────────────────────────────────────────────────────────────────────────────┐
│  nagent ▸ Blueprints ▸ [ pr-review ▾ ]   [+ New] [▶ Run] [Save] [⋯]        │
├────────────┬──────────────────────────────────────────────┬─────────────────┤
│ PALETTE    │  CANVAS — pan/zoom SVG grid                  │ INSPECTOR       │
│ ▸ Inputs   │                                              │ selected node:  │
│   Text     │   ┌────────────┐                             │ ┌─────────────┐ │
│   GitHub PR│   │ input.text │ out ──────┐              │ │ name        │ │
│   Story    │   └────────────┘           ▼              │ │ model  [▾]  │ │
│ ▸ Process  │                        ┌────────────┐     │ │ system (opt)│ │
│   LLM ✦    │   ┌────────────┐  in   │ llm.prompt │ out─┼─┼▶│ ┌─────────┐ │ │
│ ▸ Outputs  │   │ llm.prompt │◀──────┤ “review…”  │     │ │ │template │ │ │
│   Text     │   └────────────┘       └────────────┘     │ │ │{{input}}│ │ │
│            │                                  ▲ in      │ │ └─────────┘ │ │
│            │   drag output-pin → input-pin = edge;       │ │ ports list  │ │
│            │   click edge = delete; drag card = move       │ │ [Delete]    │ │
│            │                                              │ └─────────────┘ │
├────────────┴──────────────────────────────────────────────┴─────────────────┤
│ RUN VIEW (drawer over the canvas): step list + canvas with live node states  │
│  ① input.github_pr … done (12.4 KiB)   ② llm.prompt … running ⠿            │
│  ③ output.text … pending                → output rendered as markdown below │
└─────────────────────────────────────────────────────────────────────────────┘
```

- **Palette → canvas**: click a palette entry (or drag) to add a node
  at that position; nodes render as cards with a title bar, an output
  pin (right) and one input pin per accepted port (left).
- **Edges**: drag from an output pin to an input pin draws a bezier
  curve; in v1 each input pin accepts one edge (multi-edge = replace);
  click an edge to select, Del/button to remove.
- **Inspector**: per-type config form. The `llm.prompt` model field is
  a combobox fed by the grouped `llm_models` of `/api/features`
  (`http/features.rs:120`) — `provider/model` full ids, multi-provider
  landed in `cb29f97`. The template textarea autocompletes `{{…}}` with the names
  of the ports actually connected.
- **Save/validation**: `PUT /api/blueprints/:name`; 400s (cycle,
  unknown port, bad config) are mapped back onto the offending nodes /
  edges with red outlines + a message.
- **Run view** (the only run entry point in v1): "▶ Run" switches the
  canvas to run mode, first showing a form with one field per
  `input.text` node (the blueprint's input parameters — this is what
  a task fills in, §1.1), then streams `POST .../run` SSE. Each node
  card shows a live state — gray pending, blue pulsing running, green
  done (with output size), red failed (click → error text), amber
  needs-approval (v2); edges animate a flowing dash in the direction
  of the data. A bottom drawer lists the steps in order (step-by-step
  view) and renders the final `output.text` node as markdown, with
  "copy" / "send as chat message" actions. Runs are also listed per
  blueprint (`GET .../runs`) and re-openable.
- **Tasks tab** (`tasks.js`, rewritten): list of the caller's tasks
  (name → referenced blueprint) with Run (opens the blueprint editor
  in run mode), Edit blueprint, Delete. "New task" = name + pick an
  existing blueprint. The composer `/name` slash menu is fed by
  `GET /api/tasks` via `window.__nagentTasks` and opens the same run
  mode.

## 7. Phases

| Phase | Work | Status |
| --- | --- | --- |
| 1 | `crates/nagent-blueprints` (model/validate/topo/render/engine/runtime) + unit tests (cycle, ports, render+fence, topo determinism, caps) — pure, no server | **done** `7e49f4e` — `Runtime` gained `extra_node_descriptors()` (deviation from v3 plan) |
| 2 | Migrations `0020` (blueprints/tasks/blueprint_runs + drop `saved_prompts` in the same file — no separate `0021`); remove `/api/prompts*` + `prompts/` module + `saved_prompts.rs` repo + `mount_prompts` + the `auth/routes.rs:318` export ref; `nagent-db/src/blueprints.rs` + `tasks.rs`; blueprint + task CRUD/meta routes; graph validation at save; `[blueprints]` config; `BlueprintsState`; audit rows; tests (404 scoping, 409, 400 cycle) | **done** `7e49f4e` — e2e in `tests/blueprints_e2e.rs` |
| 3 | Server runtime: GitHub PR + Shortcut story fetchers + LLM adapter (folded into one `ServerRuntime` in `blueprints/runtime.rs`); run SSE endpoint + run persistence + slots/limiter/timeout; engine tests via a stub `Runtime`; redaction tests (AGENTS.md §6) | **done** `7e49f4e` — `run_blueprint_handler` SSE + persist; 2 run e2e tests |
| 4 | UI: Blueprints tab + list + SVG editor (palette/canvas/pins/edges/inspector, model combobox over `GET /v1/models`) + save-validation mapping; rewrite `tasks.js` as the task list; repoint the composer slash menu to `/api/tasks` | **done** (uncommitted) — `blueprints.js`, `blueprint-editor.js`, `tasks.js`, `chat.js` slash → `__nagentTasks` + `openRun`, `index.html` tab |
| 5 | Run view (input-parameter form for `input.text` nodes, SSE live node states, animated edges, step drawer, markdown output, run history) | **done** (uncommitted) — `blueprint-run.js` |
| 6 | Doc sync: `docs/blueprints.md`, `docs/architecture.md` (workspace table gains `nagent-blueprints` + §1.3 row), README env table + tasks/blueprints section, `examples/*.toml`; `cargo audit` | **done** — `7e49f4e` for README/architecture/example config; `docs/blueprints.md` + `docs/ui_features.md` uncommitted |
| v2 later | `tool.<agent>` output nodes behind `BLUEPRINTS_ALLOW_TOOL_OUTPUTS` + approval pause/resume (`Runtime::tool` + `NeedsApproval` event + `initial_outputs` resume already plumbed in the engine); scheduling; cross-user sharing | — |

## 8. Safety rules (repo standard, restated for this plan)

1. AGENTS.md §6: no credential in logs, error strings, SSE frames, UI
   lines, audit rows or fixtures — assert `<redacted>`; run `result`
   payloads are stored capped in the DB only, never logged.
2. External content (PR / story) injected into a prompt template is
   always fence-wrapped as untrusted (§3 render.rs).
3. Per phase: `cargo fmt`, `cargo build --all-targets --all-features`
   zero-warning, `cargo clippy`, `cargo test --workspace`, `cargo audit`
   (AGENTS.md §2/§3).
4. Doc sync in the same commit for every config/route surface that
   moves (AGENTS.md §5) — §5 table is the checklist.
5. No commit without an explicit user instruction (AGENTS.md §7).

## 9. Out of scope (v1) — roadmap for v2

- Tool output nodes and the approval pause (they arrive in v2 through
  `Runtime::tool`; `mcp_<server>_<tool>` agents ride along for free
  since they are registry entries), cycles, per-node retries, cron
  runs, cross-user sharing/gallery, streaming tokens inside a prompt
  node (the run view shows the node result when done), multi-edge
  input pins (one edge per input port in v1).
- ~~Multi-provider model ids in the picker~~ — already in v1: the
  `llm.prompt` `model` field takes `provider/model` full ids
  (multi-provider LLM landed in `cb29f97`/`fea52dd` before the
  blueprint engine was written).

## 10. Open items right after the v1 landing (2026-12-03)

Audit run on 2026-12-03 (this session), all green:

- **Backend delivery verified**: all 14 routes from §4 served by
  `build_blueprints_router`; audit rows emitted via `record_audit`
  (`blueprint_{create,update,delete,duplicate,run_ok,run_failed}`,
  `task_{create,update,delete}_ok`); per-user run slots
  (`run_slots: Arc<Semaphore>`, `try_acquire_owned` →
  `AuthError::RateLimited`) and wall-clock `max_run_seconds`
  `tokio::time::timeout` in `run_blueprint_handler`; run result
  capped + pruned (`max_runs_per_blueprint`); CSRF checked on all
  mutating handlers. Deviation from §4: no *separate*
  `[rate_limits]` entry for the run route — the semaphore slots are
  the limiter (noted, accepted).
- **UI wiring verified**: `index.html` has the Blueprints tab
  (`#mode-blueprints-btn` / `#view-blueprints`) and loads
  `blueprints.js` / `blueprint-editor.js` / `blueprint-run.js`;
  `mode.js` accepts the `blueprints` mode; every DOM id referenced
  by the four JS files exists in `index.html` (`bp-viewport` is a
  dynamically created SVG `<g>`, not a static id);
  `__nagentBlueprints.openRun` / `__nagentTasks` /
  `__nagentBlueprintEditor` / `__nagentBlueprintRun` all exported;
  `chat.js` slash menu fed by `GET /api/tasks` and opens the run
  view; `settings-io*.js` export/import format v3
  (`blueprints` + `tasks` replace `prompts`, 409 → PUT fallback);
  no leftover `/api/prompts` / `saved_prompts` reference outside
  the historical migrations and explanatory comments.
- **Build**: `cargo build --all-targets` finished clean in ~15 min —
  zero compile errors, zero code warnings (only the pre-existing
  `lints.cargo` manifest note, the build-script frontend-hash line
  and the `imap-proto`/`nom` future-incompat notes on third-party
  deps).
- **Environment gaps**: this sandbox has no `rustfmt`, `clippy` or
  `cargo audit` — `cargo fmt` / `clippy` / `audit` could not be run
  here; no `.rs` file is modified in the working tree (UI + docs
  only), so `fmt` has nothing to reformat. Run them in CI or a full
  toolchain before committing.
- Still **uncommitted** in the working tree: the UI half of phases
  4–5 plus `docs/blueprints.md` / `docs/ui_features.md` /
  `docs/architecture.md` (`blueprints.js`, `blueprint-editor.js`,
  `blueprint-run.js`, `tasks.js`, `chat.js`, `index.html`, `app.js`,
  `mode.js`, `settings-io*.js`, `style.css`, `version.txt`). Per
  AGENTS.md §7, no commit without an explicit user instruction.

## 11. Second-pass audit + gap fixes (2026-12-03, later session)

Re-audit of the uncommitted UI/docs half, then fixes. Findings:

- **Tests**: `cargo test -p nagent-blueprints` — 13/13 pass (cycle,
  ports, render+fence, topo determinism, caps, on_error stop/skip,
  truncation).
- **DOM wiring**: all 50 `getElementById` ids used by
  `blueprints.js` / `blueprint-editor.js` / `blueprint-run.js` /
  `tasks.js` exist in `index.html`; `querySelector("#…")` ids too.
  Exports land on `globalThis` (`__nagentBlueprints` with
  `openRun`/`apiFetch`, `__nagentBlueprintEditor`,
  `__nagentBlueprintRun`, `__nagentTasks`); `chat.js` consumes
  `__nagentTasks` and `__nagentFeatures` (a live getter defined via
  `Object.defineProperty`, so the editor's `modelOptions()` sees the
  grouped `llm_model_groups` / `ModelEntry{id, full_id}` from
  `/api/features`); `modechange` carries `detail.mode`;
  `__nagentChat.sendNew` exists for the run view's "send as chat
  message".
- **API cross-check**: every endpoint the JS calls matches a route in
  `blueprints/routes.rs`; SSE event names and payloads match
  `run_event_to_sse` (`node_started` / `node_output` / `node_skipped` /
  `node_error` / `run_finished{outputs, warnings}` / `run_failed` +
  terminal `data: [DONE]`; `run_finished` deliberately carries no
  `run_id` — the id lives in the run history). No `/api/prompts` /
  `saved_prompts` / `__nagentPrompts` reference left in `static/`.
- **Status codes**: graph validation failures are HTTP **400**
  (`AuthError::BadRequest`), not 422 — earlier revisions of this plan
  said 422; the e2e tests assert 400 and `docs/blueprints.md` already
  documents 400. All 422 mentions in this plan were corrected in this
  pass.
- **Gap found and fixed — no CSS**: `style.css` had zero `bp-*`
  rules, so the whole editor/run view shipped unstyled. Added the
  full block at the end of `style.css` (layout `#view-blueprints` /
  `.bp-dashboard` / `.bp-editor*`, palette, SVG canvas `bp-node` /
  `bp-edge` / `bp-pin` + state classes `selected`/`error`/`running`/
  `done`/`failed`/`skipped`/`flow` with a dash animation, inspector +
  `bp-autocomplete`, run drawer `bp-run-*` steps with counters,
  `.markdown-body` typography mirroring the chat bubble rules, and a
  `prefers-reduced-motion` collapse). Zero comments in the CSS per
  AGENTS.md §4. `bp-run-field` / `tasks-run` are styled through their
  base classes (`tasks-field` / `ghost`) on purpose.
- **Bug found and fixed**: `blueprint-run.js` had a no-op statement
  (`window.__nagentBlueprints?.apiFetch;`) in `start()`'s error path —
  removed.
- **Environment gaps unchanged**: no `rustfmt` / `clippy` /
  `cargo audit` in this sandbox; no `.rs` file is modified in the
  working tree, so `cargo fmt` has nothing to reformat. Run the full
  toolchain in CI before committing.
- Still **uncommitted**, per AGENTS.md §7. Next step when the user is
  ready: run `cargo fmt` / `clippy` / `audit` on a full toolchain,
  then commit the UI + docs half.
