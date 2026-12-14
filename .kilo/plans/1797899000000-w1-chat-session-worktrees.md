# W1 — chat-session worktrees: let the agent create its own worktree from a chat session

Status: **landed 2026-12-14** — all four phases implemented
(migration `0035_chat_sessions_worktree`, `sandboxes/chat_worktree.rs`
service + routes, the `local_git_worktree` tool, the Sandboxes tab
panel + composer badge, docs, and
`tests/sandboxes_chat_worktree_e2e.rs`); the landed surface lives in
`docs/integrations/sandboxes.md` §"Chat-session worktrees",
`docs/ui_features.md` §1.4b and the git history — removed from this
file per the backlog-only convention below. Re-audited 2026-12-14
against HEAD `7d9d2eb` (written 2026-12-22, original anchors
`f99a0f8`; `git_write_verbs` verified unchanged, still no `worktree`
verb — the invariant held: no `worktree` verb was added). Source:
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

## Deviations from the original plan (landed as described)

- **Migration number**: `0035` taken (X1 `1797897660000` had not
  landed; the free-number rule gave it to W1).
- **Re-create after removal**: `git worktree remove` keeps the
  branch, so `create_chat_worktree` deletes a stale
  `nagent/chat-<session>` branch first (the run flow never
  re-creates, so it had no precedent for this).
- **Session list**: `GET /v1/chat/sessions` entries gained a
  `worktree` field (parsed from the `chat_sessions.worktree` JSON
  column) — the composer badge and the Sandboxes tab read it.
- **Session title in the chat-worktrees list**: the list route joins
  the session titles (best effort) so the Sandboxes tab shows the
  session name, not just the id.

## 0. What landed (removed per the backlog-only convention)

The four phases shipped 2026-12-14; the landed surface lives in
`docs/integrations/sandboxes.md` §"Chat-session worktrees" +
"Tool surface inside a sandbox", `docs/ui_features.md` §1.4b,
`docs/architecture.md` (route list + tool table) and the git history.
Compact record of where each piece lives:

- **Phase 1 — server lifecycle**: migration
  `0035_chat_sessions_worktree` (`chat_sessions.worktree TEXT`, JSON
  `{"dest": …, "name": …}`; engine-portable up/down);
  `nagent-db/src/chat_sessions.rs` (`ChatSessionSummary.worktree`,
  `get_worktree` / `set_worktree` on both engines + scoped views,
  user-scoped tests); `sandboxes/worktree.rs` (`CHAT_WORKTREES_DIR_NAME`,
  `chat_branch` / `chat_worktree_rel` / `chat_worktree_path`,
  `create_chat_worktree` with stale-branch cleanup,
  `list_chat_worktrees`, `remove_chat_worktree`, shared porcelain
  parse); `sandboxes/chat_worktree.rs` (the service layer shared by
  the routes and the tool: `create` / `list` / `remove`, binding
  parse/serialize, best-effort `cleanup_session_worktree` cascade,
  `ChatWorktreeService` trait impl); three routes in
  `sandboxes/routes.rs` (`POST/GET/DELETE
  /api/sandboxes/:id/chat-worktrees[/:session_id]`, audit
  `sandbox_chat_worktree_ok` / `_failed`, session titles joined into
  the list); `ChatSessionSummaryResponse.worktree` + the
  session-delete cascade in `chat/sessions.rs`; `ChatSessionsState`
  carries the sandboxes handle (built before it in `app.rs` /
  `testing.rs`).
- **Phase 2 — the tool**: `nagent_agents::agents::ChatWorktreeSource`
  trait (agents crate) + `UserContext::chat_worktrees()` /
  `set_chat_worktrees()`; `agents/chat_worktree.rs`
  (`local_git_worktree`, `local-write-agent` feature, session id
  resolved server-side, argv server-built, confirm-per-call, fails
  closed); wired in `llm/proxy.rs` (source built when `[sandboxes]` +
  auth DB; ephemeral hint sentence via
  `prompt::chat_worktree_hint_line` when the session has a worktree)
  and `llm/tool_loop.rs` (attached to every per-round `UserContext`).
- **Phase 3 — UI**: `static/sandboxes-view.js` ("Chat worktrees"
  panel in the per-sandbox detail row with a Remove button behind
  `nagentConfirm`; composer badge `#chat-worktree-badge` resolved
  from the sandbox's chat-worktree list, decorative, re-resolved on
  sandbox-pill switch); badge element in the `chat-composer-view.js`
  template (inside the `#chat-form` Vue mount point — no new mount
  trap); `.chat-worktree-badge` CSS + the `#id[hidden]` trap entry in
  `style.css`.
- **Phase 4 — docs + e2e**: the docs listed above;
  `tests/sandboxes_chat_worktree_e2e.rs` (4 tests: full HTTP
  lifecycle incl. commit-then-dirty, cross-user 404s, 409/400
  guards, re-create after removal; sandbox-less + foreign-session
  guards; the tool-surface service path; the session-delete
  cascade). Real git fixtures, sqlite.

## 5. Phasing

| Phase | Content | Status |
| --- | --- | --- |
| 1 | migration `0035` + service fns + 3 routes + unit tests | landed |
| 2 | `local_git_worktree` tool + hint sentence | landed |
| 3 | Sandboxes tab list/remove + composer badge | landed |
| 4 | docs + e2e | landed |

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

## 7. Open questions — resolved by the landing

1. Branch-per-session vs branch-per-repo-per-session: **v1 single
   repo** landed (one worktree per session pinned to one `dest`).
   Multi-repo sessions later = `worktrees/<session_id>/<dest>` (would
   need a JSON list column).
2. Should `local_exec` gain the `worktree` verb outright instead of a
   dedicated tool? **No** — the structured tool landed; argv stays
   server-built and the audit trail clean; `git_write_verbs` still
   has no `worktree`.
3. Auto-remove on session delete: **yes** — the delete cascade
   landed (`cleanup_session_worktree`, best-effort, e2e-covered).
   Auto-remove on sandbox delete falls out of the sandbox hard
   delete.
4. Interaction with plan `1797897660000` (X1): none at the interface
   level; migration numbering shared — **W1 landed first and took
   `0035`**; X1 renumbers to `0036` when it lands.