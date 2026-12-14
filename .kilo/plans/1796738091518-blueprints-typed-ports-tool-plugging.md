# Plan — typed, pluggable ports for blueprint `tool.*` nodes ("plug the tools together")

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> §2.5 (2026-12-14) — the v3-port model, validation rules, UI, phasing
> and compatibility invariants live there; open decisions are in its
> §7-11. This annex retains the measured current state (code anchors),
> the test plan and the risk analysis. The full original is in the git
> history.

## Current state (measured)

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

## Test plan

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

## Risks and mitigations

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