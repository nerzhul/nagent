# Plan — typed, pluggable ports for blueprint `tool.*` nodes ("plug the tools together")

Status: draft for operator review — written 2026-12-09 against HEAD
`e423fea`, re-audited 2026-12-14 against HEAD `7d9d2eb`: **still
draft/not started** (no `PortType`/`PortSpec`/`output_schema`/`x-extract`
anywhere in the tree; `PortValue` is still `{ text, trusted }`).
Motivation (operator, 2026-12-09): the blueprint UX should
let users plug tools together directly — e.g. a tool that *finds* a
PR number exposes it as an output port, and the user drags an edge from
that output onto the `number` input port of `tool.github_get_pr`, in
the UI **and** at run time (typed value, not stringified text).
Related: plan 1796658886857 §4.2 P1-2 (v2 `tool.*` nodes, landed),
`docs/blueprints.md`.

## 1. Current state (measured)

- Ports are text-only: `PortValue { text: String, trusted: bool }`
  (`crates/nagent-blueprints/src/render.rs:20`). Every node has a
  single output port `out`; descriptors declare `input_ports:
  Vec<String>` + `has_output` (`model.rs:78-79`).
- `tool.*` args are a JSON template where only **string leaves** get
  `{{port}}` substitution (`render_args`, `render.rs:138`;
  `engine.rs:289`). Wiring `"number": "{{finder}}"` produces the
  *string* `"42"`, but `github_get_pr`'s schema declares `number` as an
  integer — the call fails (or silently stringifies) today. This is
  the pain point.
- Validation (`validate.rs:149-170`): `from_port` must be `out`;
  `to_port` must be a declared input port, except `llm.prompt` and
  `tool.*` accept any named port (used as template placeholders); one
  edge per input port; DAG via Kahn.
- Editor (`static/blueprint-editor.js`): one input pin + one output pin
  per node; the inspector renders an args form from
  `parameters_schema` (raw JSON toggle).
- Agent results are a single text blob (usually a JSON envelope
  `{ok, data}`); `Agent` trait (`nagent-agents/src/agents.rs`) has
  `parameters_schema()` but **no output schema**.

## 2. Proposal — "v3 ports" (typed ports, additive, backward compatible)

### 2.1 Model (`nagent-blueprints`, pure crate)

- `PortType = Text | Number | Bool | Json` (JSON-schema `type` mapped:
  string→Text, integer/number→Number, boolean→Bool, array/object→Json).
- `PortSpec { name: String, ty: PortType }`.
- `NodeDescriptor` gains two **optional** fields:
  `input_port_types: BTreeMap<String, PortType>` (absent = all declared
  `input_ports` are Text) and `output_ports: Vec<PortSpec>` (absent =
  `[out: Text]`, i.e. today's behavior). Graph `version` stays `1`;
  old graphs validate and run unchanged.
- `PortValue` gains `value: serde_json::Value` next to `text`
  (`text` = display/template stringification; `value` = typed payload).

### 2.2 Input ports of `tool.<agent>` derived from `parameters_schema`

In `ServerRuntime::extra_node_descriptors` (`blueprints/runtime.rs`),
each schema property `p` becomes an input port named exactly `p`,
typed from its schema. The legacy `input` port stays (template
placeholders keep working).

### 2.3 Output ports of `tool.<agent>` from a new `Agent::output_schema`

- `nagent-agents`: `fn output_schema(&self) -> Option<Value> { None }`
  on the `Agent` trait. `None` = single `out` Text port (unchanged).
- When `Some(schema)`, each property becomes an output `PortSpec`;
  extraction pointer via extension key `x-extract` (JSON pointer into
  the agent's JSON result envelope), default `/<prop>`.
  Example: `github_list_prs` declares
  `{ "number": { "type": "integer", "x-extract": "/data/prs/0/number" } }`
  → output port `number: Number`.
- Engine: after `run_tool`, parse the result text as JSON and resolve
  each declared port's pointer into typed `PortValue`s; on parse
  failure fall back to `out` text only (warning recorded).

### 2.4 Engine + validation

- Edge validation: source port must exist in the source descriptor's
  `output_ports`; target in the target's input specs. Type rules:
  exact match OK; `Number|Bool|Text → Text` OK (stringify);
  anything → `Json` OK; `Text → Number|Bool` **rejected at save (400)**
  with a clear message. One edge per input port (unchanged).
- Tool node execution: edges into **arg-named ports** set
  `args[port] = value` (typed) *after* `render_args`; unwired args keep
  the template behavior. `llm.prompt` unchanged (text substitution,
  untrusted ports still fence-wrapped — AGENTS.md §6 / plan §3.5
  invariant).
- The operator's example becomes: `tool.github_list_prs` → port
  `number` → edge → port `number` of `tool.github_get_pr` →
  `args.number = 42` as a real JSON integer.

### 2.5 UI (`static/blueprint-editor.js` + run view)

- One pin per declared port on the node card (inputs left, outputs
  right), label + type chip, color per type.
- Drag from an output pin to a compatible input pin only; incompatible
  drop → error toast, no edge created.
- Inspector: args-form fields that are wired by an edge are hidden /
  read-only and show the source node; unwired fields stay editable.
- Run view: show the typed value that flowed on each edge.

## 3. Compatibility and invariants (never regress)

- Graph `version` stays 1; all new descriptor fields optional; existing
  examples (`pr-review`, `issue-to-pr`, `daily-digest`) validate and
  run unchanged; `shipped_reference_blueprints_validate` keeps passing.
- `{{port}}` template mechanism is **kept** alongside typed ports
  (templates into `llm.prompt`, string leaves of args).
- Untrusted fencing unchanged: text flowing into `llm.prompt` from
  `input.*`/`tool.*` stays `<untrusted_input>`-wrapped; typed values
  plugged into args are data, but any *stringified* use still fences.
- Parked approvals (`pending_approvals`) unchanged — a typed edge does
  not bypass consent. AGENTS.md §6 redaction unchanged (approval cards
  show capped `args_summary`, never credentials).
- Zero-warning build, `cargo fmt`, `clippy -D warnings`, tests, audit
  (AGENTS.md §2); docs synced in the same commit (§5).

## 4. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | `nagent-blueprints`: `PortSpec`/`PortType`, `PortValue.value`, optional descriptor fields, edge type validation, typed edge application for tool args + unit tests | M | none |
| 2 | `nagent-server` runtime: arg input ports from `parameters_schema`; `Agent::output_schema` hook (default `None`); engine output-port extraction | S–M | phase 1 |
| 3 | Pilot agents with `output_schema`: `github_list_prs` → `number` (+ maybe `title`, `url`), `shortcut_search_stories` → `id`, `github_list_issues` → `number`; unit tests per agent | S | phase 2 |
| 4 | Editor UI: per-port pins, typed drag/drop, inspector hides wired args; run view shows flowed values | M | phases 1–2 (meta API) |
| 5 | Docs (`docs/blueprints.md` graph format + v2 section, `architecture.md`) + e2e tests (typed edge → integer arg received; type mismatch → 400; old graph still runs) | S | all |

## 5. Test plan

- Crate unit tests: port-type mapping, edge validation matrix
  (allowed/rejected pairs), typed arg application (`args.number` is
  JSON integer, not string), output extraction incl. `x-extract`
  pointers and parse-failure fallback.
- e2e (`blueprints_e2e.rs`): stub agent A with `output_schema`
  (`number: integer`), stub tool B with `number: integer` arg; wire
  A.number → B.number; run; assert B received `args.number == 42`
  (integer). Negative: Text output → Number arg edge rejected 400 at
  save. Regression: existing tool_graph (template `{{input}}`) still
  passes.
- Agent unit tests for each pilot `output_schema`.

## 6. Risks and mitigations

- **Schema drift**: an agent's result shape changes → pointer misses →
  port falls back to absent + warning; mitigated by per-agent unit
  tests pinning the envelope shape.
- **Type coercion confusion**: reject `Text→Number` at save (400) rather
  than coercing silently; allow only widening (scalar→Text, any→Json).
- **UI clutter on big schemas** (e.g. `local_exec` argv array): pins
  collapsible; Json-typed ports visually distinct; only `tool.*` and
  future structured nodes get arg pins — `llm.prompt` keeps its
  template ports.
- **Imported graphs** (settings export) can carry edges that no longer
  type-check after an agent schema change: validation at import/save
  already re-runs; on PUT, mismatched edges are rejected with the
  node id — acceptable, surfaced clearly.

## 7. Open decisions for the operator

1. Keep the `{{port}}` text-template mechanism in parallel (recommended,
   backward compat) or migrate everything to typed ports and deprecate
   placeholders in `tool.*` args?
2. Extraction convention: `x-extract` JSON pointer (recommended) vs.
   letting the agent return a `{ports: {...}}` envelope directly.
3. Should `llm.prompt` also get typed *output* ports (e.g. structured
   JSON mode) later, or stay text-only in v1 of this plan?
4. Pilot scope: only GitHub/Shortcut finders, or also email/caldav
   (e.g. `email_search` → `message_id`)?
5. UI: always show all pins, or collapse to `out`/`input` unless the
   user expands the node?
