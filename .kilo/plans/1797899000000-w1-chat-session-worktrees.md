# W1 — chat-session worktrees: let the agent create its own worktree from a chat session

Status: **plan, not started** — re-audited 2026-12-14 against HEAD
`7d9d2eb` (written 2026-12-22, original anchors `f99a0f8`;
`git_write_verbs` verified unchanged, still no `worktree` verb). Source:
user request after plan
`1797897660000` (X1+H2) — the agent currently cannot create a
worktree, because `local_exec` git policy has no `worktree` verb and
no chat-scoped worktree lifecycle exists.

Goal: from a chat session with an attached sandbox, the LLM can ask
for (or decide) a dedicated git worktree of one cloned repo, work in
it like a normal sandbox directory, commit there, and the user can
list / remove it from the Sandboxes tab. The clone itself stays
untouched — the feature is the chat analogue of the per-run worktrees
of plan `1797854580000` phases 3-4 (`sandboxes/worktree.rs`).

## 0. Measured today (why this needs work)

- Per-run worktrees exist: `<sandbox_root>/runs/<run_id>` on branch
  `nagent/run-<run_id>`, created by `sandboxes/worktree.rs::
  create_run_worktree` from the clone at `<root>/git/<dest>`, recorded
  in `blueprint_runs.worktree` (migration `0029`); listed via
  `GET /api/sandboxes/:id/worktrees` (`sandboxes/routes.rs:769-790`)
  and removed via `DELETE …/worktrees/:run_id` (`:799-840`). All git
  calls go through `worktree::git_wt` — local verbs only, scrubbed
  hermetic env, canonicalised paths, never pushed.
- The chat agent cannot do any of this: `local_exec` git verbs are
  the read-only set ∪ `[sandboxes].git_write_verbs`, and that list
  (`init clone add commit branch checkout switch restore mv rm merge
  rebase reset tag stash`) deliberately has **no `worktree`** —
  `git worktree add` is refused today (this exact gap blocked plan
  `1797897660000`). `push` / `remote` stay refused regardless.
- `local_exec` inside a sandbox is confined to the sandbox root only
  (`local_exec.rs` sandbox-confinement block, ~`:700-760`) — a worktree
  under `<root>/worktrees/…` is inside that root, so fs tools and exec
  already work there once the directory exists.
- The ephemeral sandbox hint (docs `sandboxes.md`, "Tool surface")
  tells the LLM the sandbox root; nothing tells it about worktrees.

## 1. Phase 1 — server: chat worktrees lifecycle

Reuse `worktree.rs` machinery; do not fork `git_wt`.

1. Layout: worktrees live at `<sandbox_root>/worktrees/<session_id>`
   on local branch `nagent/chat-<session_id>` (mirror `run_branch` /
   `worktree_rel` / `worktree_path` with a `chat_` prefix; new const
   `CHAT_WORKTREES_DIR_NAME = "worktrees"`). One worktree per chat
   session, per repo is **not** allowed in v1 — the session picks one
   `dest` when creating and keeps it (re-create after removal).
2. Persistence: migration `0035` or `0036_chat_sessions_worktree`
   (`0032` = `chat_tool_events`, `0033` = `project_maps`, `0034` =
   `chat_tool_events_duration` are taken; X1 targets `0035` per plan
   `1797897660000` §4 — whoever lands second takes the next free
   number, same convention):
   `ALTER TABLE chat_sessions ADD COLUMN worktree TEXT` — a single
   directory name under `worktrees/` plus the repo `dest`, stored as
   JSON `{"dest": ..., "name": ...}` or two columns; engine-portable
   single up/down pair (0028 pattern). `ChatSessionSummary` gains the
   field with `#[serde(default)]`.
3. Routes in `sandboxes/routes.rs` next to the run-worktree pair,
   same auth + CSRF + ownership-checked sandbox id + write-capability
   gates (foreign sandbox → 404, cross-user indistinguishable):
   - `POST /api/sandboxes/:id/chat-worktrees` — body
     `{session_id, dest, base?}`. Validates `session_id` belongs to
     the caller and its sandbox is `id`; resolves `dest` through
     `diff::resolve_repo_dir` (confined under `<root>/git/`); refuses
     when the session already has a worktree (409); calls
     `worktree::create_run_worktree`-shaped `create_chat_worktree`
     with a session-derived branch; records the row. Audit
     `sandbox_chat_worktree_ok` / `_failed` (kind only).
   - `GET /api/sandboxes/:id/chat-worktrees` — list `{data:
     [{session_id, dest, path, branch, head, size_bytes, dirty}]}`,
     reusing the porcelain parse of `list_worktrees` filtered to the
     `worktrees/` dir; cap 100.
   - `DELETE /api/sandboxes/:id/chat-worktrees/:session_id` —
     `remove_worktree_at` + `worktree prune`, clears the session row.
   - Session delete already cascades: hook removal there too (mirror
     the run-delete behaviour).
4. Unit tests in `worktree.rs` (branch/name helpers, confinement
   refusal on escape) mirroring `branch_and_rel_are_stable_and_safe`.

## 2. Phase 2 — agent tool: `local_git_worktree`

One new granular tool in `nagent-agents` (registered with
`local-write-agent`, so it needs the write capability):

- `local_git_worktree(action, dest?, session_id?)` — actions
  `create` / `list` / `remove`. It is **not** a raw git escape hatch:
  argv is built server-side from validated inputs only (`dest` must
  resolve to an existing clone; `base` must pass `diff::
  validate_base`), and the call goes through the same sandbox-confined
  paths as the routes (the tool handler calls the same service
  functions, not `local_exec`'s validator). Inline approval card as
  every `local_*` call (session "always allow" applies).
- `session_id` defaults to the chat session the tool call belongs to
  (server-resolved, never client-sent) — the LLM cannot target
  another user's session.
- The ephemeral sandbox hint gains one sentence when the session has
  a worktree: `Chat worktree: worktrees/<name> on branch
  nagent/chat-… — local_* tools work inside it like any directory.`
  Injected per-request, never persisted (same rules as the sandbox
  hint).

## 3. Phase 3 — UI (Sandboxes tab)

- Per-repo row gains a "Worktrees" affordance listing chat worktrees
  (session name, branch, head, dirty) with a Remove button
  (`nagentConfirm`, destructive). Reuses the run-worktree list
  rendering in `static/sandboxes-view.js`.
- The chat composer pill area shows the active worktree branch as a
  small badge next to the sandbox pill when the session has one;
  tooltip = path + head. No new mount point — plain DOM inside the
  existing composer row.

## 4. Phase 4 — docs + e2e

- `docs/integrations/sandboxes.md`: new section "Chat-session
  worktrees" (layout, routes, tool, invariants); `docs/architecture.md`
  route table. Same commit as code (AGENTS.md §5).
- e2e `crates/nagent-server/tests/sandboxes_chat_worktree_e2e.rs`,
  modelled on `sandboxes_worktree_e2e.rs`: create via route →
  worktree exists on branch `nagent/chat-…` → `local_exec` (or the
  tool) can `add`/`commit` inside it → list shows dirty → remove
  clears dir + row → cross-user 404 everywhere → second create is a
  409. Real git fixtures, sqlite.

## 5. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | migration `0035`/`0036` + service fns + 3 routes + unit tests | M | none (numbering follows landing order with X1) |
| 2 | `local_git_worktree` tool + hint sentence | S–M | phase 1 |
| 3 | Sandboxes tab list/remove + composer badge | S | phase 1 |
| 4 | docs + e2e | S | phases 1–2 |

Phases 2 and 3 are independent and can land in either order.

## 6. Invariants (never regress)

- Worktree add/remove stay **local git verbs only** through
  `git_wt`-shaped scrubbed spawns; no remote verb, no credential in
  argv/env/logs (AGENTS.md §6). `push` / `remote` remain refused
  everywhere, including in the new tool — the branch is never pushed.
- Every path canonicalised and required under the canonical sandbox
  root; symlink refusal as in `FsSandbox`; foreign sandbox/session →
  indistinguishable 404; ownership resolved server-side, never from a
  client-sent path.
- No `worktree` verb is added to `git_write_verbs` — the tool is the
  only way to create chat worktrees, so policy stays auditable in one
  place.
- Quota: creation counts toward `max_total_bytes_per_user` the same
  way run worktrees do; removal is a hard delete confined under
  `worktrees/`.
- Zero-warning build, `cargo fmt` / `clippy` / `cargo audit` clean;
  SQL engine-portable single pair; JS/CSS zero comments, English-only
  UI strings; `[hidden]` / Vue mount-point traps respected (AGENTS.md
  §2, §8).
- Archive/delete interplay: deleting a session removes its worktree;
  archiving (X1) does **not** — an archived session keeps its
  worktree until removed manually.

## 7. Open questions

1. Branch-per-session vs branch-per-repo-per-session: v1 = one
   worktree per session pinned to one `dest` (simplest lifecycle).
   Multi-repo sessions later = `worktrees/<session_id>/<dest>` (would
   need a JSON list column). (Recommend: v1 single repo.)
2. Should `local_exec` gain the `worktree` verb outright instead of a
   dedicated tool? (Recommend: no — a structured tool keeps argv
   server-built and the audit trail clean; raw `worktree add` with an
   arbitrary path is exactly what the confinement model avoids.)
3. Auto-remove on session delete: yes (phase 1 item 4). Auto-remove
   on sandbox delete falls out of the sandbox hard delete.
4. Interaction with plan `1797897660000` (X1): none at the interface
   level; only migration numbering (`0035` vs `0036`) is shared —
   whoever lands second renumbers.