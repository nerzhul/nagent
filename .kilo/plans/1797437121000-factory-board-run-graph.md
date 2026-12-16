# Factory Board — graph + kanban operator console for the software factory (HL11)

Status: **proposed 2026-12-16** after the operator reviewed a reference
agent-orchestration board (graph view with swimlanes, DAG dependency
edges, status badges, agent chips, autonomy badge, zoom controls). Not
implemented; operator ranking pending (proposed slot: **P2-8**). Item
id **HL11** — pillar A (software factory / dev harness) family, after
HL1–HL10.

## 1. Goal and scope

Reproduce the reference UI family for pillar A: **one surface where the
factory pipeline is visible as a dependency graph of work items**, each
card backed by a real run (blueprint/harness run in a sandbox worktree),
a head branch + draft PR, and human gates. The board is the operator
console for the HL1 intake→draft-PR loop: what is queued, what an agent
is doing right now, what waits on a human, what already merged.

In scope:

- lanes (work streams) + cards + DAG dependency edges + derived status;
- Graph view (lanes × DAG) and Board view (kanban columns by status);
- card drill-down into the run view (HL5 checkpoint UI);
- human gates visible on cards (pending approvals, H3 checkpoints,
  HL1 PR gate); autonomy badge over HL2 scoped grants;
- zoom/pan controls, progress + per-status counters, filters;
- live card updates (SSE over the persisted `run_events`).

Out of scope (invariants and §9):

- no route dispatches an agent by name from the board; starting a run
  goes through the existing run API / tool loop only;
- no push/merge/revert verbs anywhere in the UI; PR links read-only;
- no cross-user boards (everything `for_user`-scoped);
- no timeline/calendar view, no drag-to-dispatch.

## 2. Reference UI → nagent mapping

| Reference element | nagent backing |
| --- | --- |
| Lane (swimlane band, `1/3` progress) | `factory_lanes` row; progress = done/total of its tasks |
| Card id chip (`WP-01`) | derived display ref `${lane_prefix}-${seq}` per user |
| Card status badge (Done/Doing/Blocked) | derived status (§3), never stored raw except manual pin (`cancelled`) |
| Agent chip (`codex-coordinator · 1m ago`) | assigned agent + model from the run inputs, plus last `run_events` ts |
| Thread count (`💬 14`) | audit thread: approvals + decisions on the task (`pending_approvals`, `chat_tool_events` decisions) |
| DAG edge (curved arrow) | `factory_task_deps` row (task blocked-by task) |
| Hatched card + lock chip (`blocked by QA-01`) | derived `blocked`: unmet dependency, parked approval, or red CI/failed run |
| `YOLO 21` autonomy badge | count of tasks running under HL2 scoped grants (created by the autonomy surfaces — schedule l3 etc.; dormant in v1); click opens the scoped-grants manager — never a global override |
| Top bar progress % + status counters | aggregate over the user's factory tasks |
| Graph / Board toggle | two layouts over the same payload (`GET /api/factory/graph`) |
| Bottom-right zoom cluster | pan/zoom controls over the SVG canvas |
| `New task` | HL1 intake form → creates the card (+ optional first run) |

## 3. Data model (migration `0045_factory_board`)

Naming note: the existing `tasks` table is a *saved parameterized
blueprint run* (`blueprint_id NOT NULL`, cascade-delete); factory work
items are a different lifecycle and get their own entity to avoid the
collision.

- `factory_tasks`: `id`, `user_id`, `lane_id`, `title`, `body`,
  `position`, `run_id` (latest run, nullable), `blueprint_id`
  (nullable — a work item exists before any runbook is attached),
  `sandbox_id` (nullable worktree), `auto_pr` (bool — mirrors the HL1
  per-task scoped grant for the badge), `manual_status` (nullable, only
  `cancelled`), timestamps. `UNIQUE (user_id, title)` optional.
- `factory_task_deps`: `(task_id, depends_on_id)`, both user-scoped,
  `ON DELETE CASCADE`; **cycle-checked at save → 400**.
- `factory_lanes`: `id`, `user_id`, `name`, `prefix` (display-ref
  prefix), `position`.
- Derived status is a **pure function**
  `fn factory_status(task, run, approvals, ci) -> FactoryStatus`
  (`todo | doing | blocked | review | done | cancelled`) in Rust, unit
  tested; mapping: no run → `todo`; run active → `doing`; parked
  approval / unmet dep / failed run / red CI → `blocked`; draft PR open
  → `review`; merged or verified closed → `done`.

## 4. API surface

- `GET/POST/PATCH/DELETE /api/factory/tasks`, `/api/factory/lanes`,
  `/api/factory/tasks/:id/deps` (cycle → 400; foreign id → 404);
- `GET /api/factory/graph` → `{ lanes[], nodes[], edges[] }` feeding
  both views;
- `POST /api/factory/tasks/:id/run` → starts a run through the
  **existing** blueprint/harness run path (HL2 rails apply);
- approvals reuse the pending-approvals queue, surfaced per card;
- live updates: extend the run SSE channel with a `factory` frame so
  cards move without polling (`run_events` is already persisted).

## 5. UI

- New mode `factory` in `mode.js` (`VALID_MODES` + sidebar entry +
  command palette); `view-factory` mount point.
- Components: `factory-board-view.js` (toggle + topbar: progress,
  counters, autonomy badge, filters), `factory-graph-canvas.js` (SVG
  lanes/cards/edges — reuse the `blueprint-editor.js` SVG scaffolding
  (`svgEl`, bezier edge paths, port pins) plus a pan/zoom cluster),
  `factory-card.js`, `factory-run-panel.js` (drill-down = HL5 run view:
  test output, diff preview, one-click approve/reject).
- Board view: kanban columns by derived status; **drag only reorders /
  moves lanes** — status is derived, never dragged (no desync).
- Per §4.2: new components in TS once phases 0–1 land; until then plain
  static JS consistent with the existing files. Zero comments in
  JS/CSS/HTML (AGENTS.md §4); `[hidden]` specificity traps respected.

## 6. Safety and invariants

- Observability + human gates only; no agent-dispatch route (AGENTS.md
  §9); run start honors HL2 scoped grants and caps.
- Never push / merge / revert from the board; draft-PR invariant
  unchanged; PR state read-only from the GitHub cache.
- No credential in any card payload or error path (AGENTS.md §6); run
  results stay capped + redacted as today.
- Per-user scoping on every table/route; audit rows carry names and
  statuses only.
- Zero-warning build (`fmt`, `clippy`, `audit`); docs synced in the same
  commit (`docs/architecture.md`, mode list, `--help`-adjacent surfaces).

## 7. Phases and effort (M total)

1. **Phase 0 — model + API + Board** (M): migration 0045, status
   derivation fn + unit tests, CRUD + graph endpoints, kanban Board
   view, card → existing run view link.
2. **Phase 1 — Graph view** (M): lanes + DAG SVG, bezier edges, hatched
   blocked cards + lock chips, pan/zoom, lane progress.
3. **Phase 2 — gates & autonomy** (S–M): approval chips on cards with
   one-click approve/reject (H3/HL5), autonomy badge over HL2 grants,
   audit thread counts, SSE live updates.
4. **Phase 3 — polish** (S): filters (lane/agent/status), command
   palette, e2e (graph contract, cycle 400, cross-user 404, static
   assets), docs sync.

## 8. Tests

- Unit: `factory_status` derivation matrix; dep cycle detection;
  display-ref derivation.
- E2E: graph endpoint contract (lanes/nodes/edges shape), cross-user
  404/403, run-start through the existing path with HL2 rails, static
  asset freshness unchanged.

## 9. Open decisions (operator)

1. Lane semantics: epics/streams (reference UI) vs repos/sandboxes?
   Proposal: free-form streams; a lane may later link a sandbox.
2. Graph layout: automatic topological layering per lane (reference UI
   look) vs stored manual positions? Proposal: auto layout by default,
   optional stored `position` override per card.
3. Board drag semantics: reorder/lanes only (proposal) vs allow
   forcing derived statuses (rejected — desync risk).
4. Autonomy badge count: active scoped grants vs tasks with `auto_pr`?
   Proposal: tasks currently running under a scoped grant.
5. Rank: P2-8 as proposed, or promoted next to P1-2 (HL5) since the
   board subsumes the HL5 run list.