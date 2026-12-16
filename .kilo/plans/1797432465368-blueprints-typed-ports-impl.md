# Work plan — typed ports for blueprint `tool.*` nodes (P1-3, consolidated §2.5)

Status: proposed 2026-12-16 against HEAD `fbf29de`. Backlog ID **P1-3**
(consolidated plan `.kilo/plans/1797281405596-consolidated-global-plan.md`
§2.5). Design + risk record: annex
`.kilo/plans/1796738091518-blueprints-typed-ports-tool-plugging.md`.

Pain point (measured): ports are text-only — `PortValue { text, trusted }`
(`nagent-blueprints/src/render.rs:20`), every node has one `out` port,
and `tool.*` args are a JSON template where only string leaves get
`{{port}}` substitution (`render_args`, `render.rs:138`; applied at
`engine.rs:288-289`). Wiring `"number": "{{finder}}"` yields the *string*
`"42"`; `github_get_pr` declares `number: integer` — the call fails or
silently stringifies.

Goal: drag an edge from a tool's typed output port onto another tool's
arg-named input port and have the callee receive a real JSON value.

## Design (fixed decisions; open ones in consolidated §7-10)

- `PortType = Text | Number | Bool | Json` (`nagent-blueprints/src/model.rs`).
- `NodeDescriptor` gains `input_port_types: Vec<(String, PortType)>` and
  `output_ports: Vec<PortSpec { name, ty }>`, both `#[serde(default)]` —
  absent = today's behavior (`input`/`out: Text`). `GRAPH_VERSION` stays
  **1**: old graphs validate and run unchanged.
- `PortValue` gains `value: serde_json::Value` next to `text`.
- `Agent` trait (`nagent-agents/src/agents.rs`, next to
  `parameters_schema()` at :834) gains `fn output_schema(&self) ->
  Option<Value> { None }` — default keeps all 85 descriptor call sites
  untouched. Extraction pointer via `x-extract` JSON pointer into the
  agent's `{ok, data}` envelope; parse failure falls back to `out` text
  + recorded warning.
- Edge compatibility (enforced at save, 400): exact match OK,
  scalar→Text OK, any→Json OK, **Text→Number|Bool rejected**; one edge
  per input port unchanged; DAG via Kahn unchanged (`validate.rs:93-180`).
- Engine: edges into arg-named ports set `args[port] = value` (typed)
  **after** `render_args` (`engine.rs:288-289`); unwired args keep
  template behavior. `llm.prompt` keeps text substitution; untrusted
  fencing (`render.rs` UNTRUSTED markers) applies to text ports unchanged.
  Parked approvals unchanged — a typed edge never bypasses consent.

## Phases

| Phase | Content | Files | Effort | Depends on |
| --- | --- | --- | --- | --- |
| **1 — model + validation** | `PortType`, `PortSpec`, new `NodeDescriptor` fields, `PortValue.value`; edge type-compat matrix in `validate.rs`; unit tests (mapping, allowed/rejected pairs, old graphs still validate) | `nagent-blueprints/src/{model,validate}.rs` | M | none |
| **2 — runtime + output hook** | `Agent::output_schema()` default-None; `ServerRuntime::extra_node_descriptors` (`runtime.rs:462-528`) derives `tool.*` input port types from `parameters_schema().properties` and output ports from `output_schema()` + `x-extract`; engine applies typed edge values post-`render_args`; extraction helper with fallback; unit tests (typed arg application, extraction, fallback) | `nagent-agents/src/agents.rs`, `nagent-server/src/blueprints/runtime.rs`, `nagent-blueprints/src/{engine,render}.rs` | S–M | 1 |
| **3 — pilot agents** | `output_schema` for `github_list_prs` → `number`, `github_list_issues` → `number`, `shortcut_search_stories` → `id`; per-agent unit tests pinning the envelope shape | `nagent-github`, `nagent-shortcut` agents | S | 2 |
| **4 — editor + run view UI** | one pin per declared port (inputs left, outputs right) with label + type chip + per-type color (`blueprint-editor.js` pin rendering, `from_port: "out"` generalized at :216); drag only to compatible pins (toast otherwise); inspector hides/locks edge-wired args and shows the source node; run view shows the typed value that flowed on each edge | `static/blueprint-editor.js`, `static/blueprint-run*.js`, `style.css` (zero comments, AGENTS.md §4) | M | 1–2 |
| **5 — docs + e2e** | `docs/blueprints.md` + `docs/architecture.md` same commit (AGENTS.md §5); e2e per annex test plan: stub agent A `output_schema {number: integer}` → stub tool B `number: integer` arg, assert B received `args.number == 42` (integer); negative Text→Number edge rejected 400 at save; regression: existing template graph still passes | `crates/nagent-server/tests/blueprints_e2e.rs`, docs | S | 1–3 |

## Invariants (never regress)

- Graph `version` stays 1; existing graphs (incl. settings-export imports)
  validate and run unchanged; mismatched edges on PUT rejected with the
  node id.
- Untrusted fencing unchanged on all text flow; no credential in
  approval cards or run view (`args_summary` stays capped, AGENTS.md §6).
- Typed edges never bypass the approval ladder; parked approvals behave
  as today.
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean; e2e
  suites stay green (AGENTS.md §2–§3).

## Risks (from the annex)

- Schema drift on an agent's result → pointer miss → fallback to `out`
  + warning; pinned by per-agent envelope tests (phase 3).
- No silent coercion: Text→Number|Bool rejected at save, never coerced.
- UI clutter on big schemas (`local_exec` argv): pins collapsible;
  Json ports visually distinct; only `tool.*` nodes get arg pins.
