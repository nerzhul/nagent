# Spec-first loop

`specs/` — the planning layer between a chat idea and the execution
machinery (plan `1797495944528`, HL6 / P1-6 consolidated §2.7,
migration `0009`). Intake produces a spec document in the attached
sandbox (`.nagent/specs/<id>.md`, versioned with the repo), then plan →
tasks; **each transition is a human gate** and the chat auto-switches
to Plan mode (H4) at each step.

## What a spec is

A `specs` row binds ONE chat session to a lifecycle stage; the
**document** (three sections: `## Spec`, `## Plan`, `## Tasks`) lives
only in the session's chat worktree (W1) — the repo is the store of
record for content, the row for state:

| field | meaning |
| --- | --- |
| `id` | UUID; also the `<id>` of `.nagent/specs/<id>.md` |
| `session_id` / `sandbox_id` | the worktree the document lives in (`SET NULL` — the row + gate audit outlive the worktree) |
| `title` / `intake` | the headline + the bounded original ask (16 KiB) |
| `stage` | the state machine below |
| `spec_path` | `.nagent/specs/<id>.md`, worktree-relative (server-built) |

### Stage machine

```
spec_draft → spec_review → plan_draft → plan_review → tasks_draft → tasks_review → tasked
                │ (reject)      │ (reject)               │ (reject)
                └→ spec_draft   └→ plan_draft           └→ tasks_draft
```

- Only the section open at the current `*_draft` stage accepts writes —
  an **approved section is locked** for the life of the spec.
- A reject returns to the matching draft (revision loop, never
  terminal).
- Every transition is a compare-and-set on the row: two concurrent
  writers can never double-advance a spec.

## The two writers

### `spec_write` — the model's governed write

A chat tool (agent `spec_write`, cargo feature `spec-write-agent`)
joining `PLAN_MODE_TOOLS` next to `todo_write` under the same D5
justification: a *governed* session-artifact write, not a general file
write. The server (`specs/source.rs`, the `SpecSource` capability)
resolves the session's OWN worktree, builds the path itself, validates
the section against the stage machine, caps the body
(`[specs].max_body_bytes`), merges the section into the document and —
on `request_review` — CAS-es the stage to the gate. It never commits
and never pushes. Every general write tool stays filtered out and
dispatch-gated in Plan mode.

**The worktree is bootstrapped, never required up front.** Plan mode
cannot run `local_git_worktree` (Act-mode only), so a session without a
worktree would deadlock the loop. When the first write finds no worktree
binding (or a stale one), the server creates the session's worktree from
its sandbox's repo clone with the same W1 service the tool and the
sandbox routes use. Every missing prerequisite then names its own
remediation in the tool error: no sandbox attached → the chat-header
picker; no repo clone → the Sandboxes tab; read-only sandbox → enable
writes; several clones → create the worktree for the intended repo
explicitly. A phantom session id is reported as such, never as a
worktree failure.

### `POST /api/specs/:id/decide` — the human's gate

The ONLY path that approves or rejects. Authenticated caller + CSRF +
ownership; the stage must be `*_review` (`409` otherwise). Each
decision writes a `spec_gate_decided` audit row (`target_service =
specs`, ids/stages only — never content) and broadcasts a best-effort
`SpecStage` push. There is deliberately no auto-approval path: the HL2
scoped-grant machinery stays dormant for spec gates.

## HTTP surface

| method | path | meaning |
| --- | --- | --- |
| `GET` | `/api/specs?session_id=` | the caller's specs (optionally one session's), newest activity first |
| `GET` | `/api/specs/:id` | one spec's lifecycle row |
| `GET` | `/api/specs/:id/document` | the worktree file, read through the session's own binding (capped at `3 × max_body_bytes + 4 KiB`; `409` when the session or worktree is gone) |
| `POST` | `/api/specs/:id/decide` | `{decision: "approve" \| "reject"}` — the human gate |
| `DELETE` | `/api/specs/:id` | drop the lifecycle row (the worktree file stays — it is repo content) |

Mounted on the auth-protected subtree only when `[specs].enabled` and
the sandboxes subsystem are on.

## Chat integration

- **Push**: a `SpecStage {spec_id, session_id, stage, title}` event on
  the reminders `/api/events` WebSocket (best-effort — without
  `[reminders].enabled` there is no hub and the UI refreshes on open).
- **Plan-mode routing**: when `spec_write` is registered AND its source
  is wired, the Plan-mode system block routes feature work through the
  loop — draft the `spec` section, `request_review` per section, and
  the plan/tasks go into the document, never into plain chat text. The
  block's read-only surface list is the intersection of the static
  plan-mode set and the registered agents, so an unregistered tool is
  never dangled. Without the loop available the block keeps the plain
  inline-plan contract.
- **Frontend** (`static/chat/specs.js` + the `spec_stage` branch in
  `activity.js`): browser notification on every stage change; while a
  gate is open on the ACTIVE session the chat re-asserts **Plan mode**
  (the read-only guardrail — the decision stays human); the header
  **Specs** button carries a pending-gate badge, the popover lists the
  session's specs with stage badges and renders the document through
  the sanitized markdown pipeline (`markdownToHtml` — marked +
  DOMPurify).
- **Gate actions**: Approve / Reject post the decision; **Approve &
  continue** additionally chains a normal chat turn (the decide API is
  unchanged): gates 1/2 prompt the next section draft (still Plan
  mode); the tasks gate flips the session to Apply first — the button
  click is the conscious act — and prompts the implementation. Plain
  **Approve** never runs the model.

## Why the lifecycle is in the DB and not in the document

In Apply mode the model can write any worktree file, including
`.nagent/specs/<id>.md` — a stage stored in the document could be
self-approved. The gates live server-side (authenticated `decide`
route, CAS transitions, audit rows), the document stays the content
store of record, and git makes the approved bytes immutable once a
human commits the file (the row + audit outlive the worktree either
way).

## Config

`[specs]` section (mirrored by `SPECS_*` env vars, see
`docs/examples/config.toml.example`):

| key | env | default | meaning |
| --- | --- | --- | --- |
| `enabled` | `SPECS_ENABLED` | `true` | master switch — no routes, no tool source when `false` |
| `max_body_bytes` | `SPECS_MAX_BODY_BYTES` | `65536` | hard cap on one section body |
| `max_specs_per_user` | `SPECS_MAX_SPECS_PER_USER` | `50` | per-user spec cap |

The subsystem requires the sandboxes subsystem (documents live in
session worktrees). v1 task semantics: the `## Tasks` section is a
markdown checklist inside the document — execution happens through the
existing machinery (chat in the worktree, HL1 runs, P1-4 triggers);
promoting tasks to first-class rows is the HL11 (P2-8) territory.