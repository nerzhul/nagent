# Plan — `todo_write`: per-session task-progress tool

> **Landed 2026-12-15** against HEAD `00e71d6` — pruned to the sole
> outstanding item below; the full original spec (tool schema,
> `TodoStore` design, re-injection funnels, widget surfaces, phases,
> tests, risks, decisions D1–D9) is in the git history. Referenced from
> `.kilo/plans/1797281405596-consolidated-global-plan.md` §2.1 (H8).

## Landed

- **Phases 1–3 (`36498c2`)** — `TodoStore` keyed by the authenticated
  `(user, session)` pair (`nagent-agents/src/agents/todo_store.rs`),
  gated `todo_write` agent (`todo-write-agent` feature, `all-agents`),
  full-replacement semantics + hard validation (exactly one
  `in_progress`, caps 20 items × 280 chars), `<todo_list>`
  re-injection at every compaction funnel, `PLAN_MODE_TOOLS` entry,
  e2e `crates/nagent-server/tests/todo_write_e2e.rs`.
- **Phase 4 chat widget (`775f23f`, `00e71d6`)** — inline cards in
  the bubble stream, header popover with progress badge
  (`static/chat/todo-strip.js`; the strip was dropped in favor of the
  popover), hydrate endpoint `GET /v1/chat/session/:sid/todos`.

## Outstanding (S)

- `scripts/verify-todo-widget.ts` — Deno verify script for the widget:
  render/update from a `todo_write` result frame, suitability gate
  (no list → hidden, cleared → hidden), hydrate-on-reload from the
  endpoint, `[hidden]` entries in `style.css`, cross-user isolation.
