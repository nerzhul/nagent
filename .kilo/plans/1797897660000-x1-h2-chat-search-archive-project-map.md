# X1 + H2 — chat session search/archive, and the cached project map (H2 spec: plan 1797854520000)

Status: **plan, not started** (written 2026-12-22). Anchors verified
against HEAD `fa4b687`. Source: roadmap `1796658886857` §1.3 **X1**
("In-session + session search/archive", S–M, no deps, ranked under
**P1-3**) and §5 **H2** ("cached project map per allowed root", M).

Note on H2: a full implementation spec for H1+H2 already exists — plan
`1797854520000` (P1-1). This plan does **not** re-specify H2; §4 below
only fixes the bundling (migration numbering + sequencing) with X1.
Implement H2 from `1797854520000`.

## 0. Measured today (why X1 needs work)

- Sessions are server-side since `fa4b687` (plan `1796922474025`
  phases 0–2): UI session id == server id, list via
  `GET /v1/chat/sessions` (`chat/sessions.rs::list_handler`, capped at
  100, most recently active first, **no query param**), rename via
  `PATCH /v1/chat/session/:sid/title`, delete via
  `DELETE /v1/chat/session/:sid`. All mounted in
  `build_chat_session_router` (`documents/routes.rs:68-124`); the
  messages sub-router (`:102-121`) adds
  `GET/POST /v1/chat/session/:sid/messages` etc. — `list_handler`
  (`chat/messages.rs:271`) returns **all** messages oldest-first, no
  search.
- DB layer: `ScopedChatSessions::list(limit)`
  (`nagent-db/src/chat_sessions.rs:248`, Sqlite/Postgres enum dispatch
  at `:131`), `ScopedChatMessages::list(session_id)`
  (`nagent-db/src/chat_messages.rs:354`). Migrations are flat
  `<version>_<name>.{up,down}.sql` pairs in
  `crates/nagent-db/src/migrations/`, latest at HEAD = `0028`
  (single engine-portable `ALTER TABLE`, cf. `0028_chat_sessions_title.up.sql`).
- Client: `chat-sessions.js` keeps an in-memory cache only
  (`HISTORY_CAP = 200` per session), `chat/sessions.js` renders the
  sidebar list via `window.__nagentSessionList.setSessions(...)`, and
  the list UI is the `app-sidebar.js` Vue app (`#chat-sessions` inside
  `#app-sidebar` — Vue mount-point trap, AGENTS.md §8 item 2).
  `chat/server-sync.js` has `refreshSessionsFromServer` /
  `mintServerSession` / `renameServerSession` / `deleteServerSession`.
- Prior art for the in-session half: plan `1791234616248` item **A4**
  (filter bar atop `#chat-messages`, `/` focuses it, non-matching
  messages dimmed without destroying the DOM — required for
  re-streaming — plus next/previous match buttons).
- e2e contract: `tests/chat_sessions_cross_user_e2e.rs` (cross-user =
  indistinguishable 403/404).

## 1. Phase 1 — server: archive flag + search endpoints

1. Migration `0032_chat_sessions_archived` (`0029` =
   `blueprint_runs.worktree` and `0030` = `tasks.require_green_ci`,
   both landed with the H3/H4 phase 3-4 work; renumber if another pair
   lands first): `ALTER TABLE chat_sessions ADD COLUMN
   archived <bool> NOT NULL DEFAULT false` — same single-file
   engine-portable pattern as `0028`.
2. Repo layer (`nagent-db/src/chat_sessions.rs`, both engine arms):
   `set_archived(session_id, archived) -> u64` (0 rows = foreign/
   missing session → indistinguishable 404), and extend the list with
   `list_filtered(limit, q: Option<&str>, include_archived: bool)` —
   `title` LIKE match with `%`/`_` escaped and `q` capped at 100
   chars, `archived = false` filter unless `include_archived`. Keep the
   existing `list(limit)` signature; add the new method alongside.
   `ChatSessionSummary` gains `archived: bool`.
3. Messages repo (`nagent-db/src/chat_messages.rs`): `search(session_id,
   q, limit)` — `content LIKE` (escaped, `q` ≤ 100 chars), capped at
   50 matches, returns full `MessageRecord`s (id + ordinal) so the UI
   can scroll to them.
4. Routes (`build_chat_session_router`, `documents/routes.rs:68-124`,
   plus handlers in `chat/sessions.rs` / `chat/messages.rs`):
   - `PATCH /v1/chat/session/:sid/archive {"archived": bool}` — CSRF,
     `for_user`, 404 when not owned. Mount next to the title route.
   - `GET /v1/chat/sessions?q=&include_archived=` — extend
     `list_handler`; `q` optional.
   - `GET /v1/chat/session/:sid/messages?q=` — `verify_session` first
     (foreign session = same 403 shape as today), then the capped
     search.
   - Summary response gains `archived` (`#[serde(default)]`).

## 2. Phase 2 — sidebar: session search + archive UI

1. Search input above `#chat-sessions` in the **`app-sidebar.js` Vue
   template** (the `#app-sidebar` children are recreated on mount —
   the input must live in the template, wired after mount with the
   `__nagentWired` expando pattern, AGENTS.md §8 item 2). Debounced
   (150 ms); filters the loaded list client-side by title, and when
   the server list hit the 100 cap, falls back to `GET
   /v1/chat/sessions?q=`. Empty state row "No matching chat".
2. Archive button per session row (next to the existing delete trash
   icon, hover-revealed like it), confirm via the existing
   `nagentConfirm`, calls `PATCH .../archive {"archived": true}`,
   re-renders. An "Archived" collapsible section at the bottom of the
   list (shown when non-empty, persisted open/closed in
   `nagent.sidebar.archivedOpen`) lists archived sessions with an
   unarchive button; archived sessions are excluded from the default
   list and from search results unless `include_archived`.
3. `chat/sessions.js`: keep the local cache shape; add
   `archived` to the session objects mirrored from the server summary
   (server wins, as today). New CSS for the search input / archived
   section; any element toggled via `hidden` gets its `#id[hidden]`
   entry (AGENTS.md §8 item 3).

## 3. Phase 3 — in-session search (builds on 1791234616248 A4)

1. Filter bar atop `#chat-messages`: `/` focuses it (when the composer
   is not focused), live-filters the loaded history client-side
   (dim non-matching, DOM preserved for re-streaming), match count +
   next/previous buttons scrolling to matches.
2. "Search full history" button: `GET
   /v1/chat/session/:sid/messages?q=` for sessions beyond the
   client-side `HISTORY_CAP = 200`; results listed in the bar, clicking
   one loads/scrolls to it (the message is fetched with the session
   on open).

## 4. Phase 4 — H2 bundling (spec lives in 1797854520000)

- H2 (cached project map per project root, migration `0030`,
  `GET /api/sandboxes/:id/project-map?repo=<dest>` + `…/project-maps`,
  injection into the run `UserContext`) is implemented from plan
  `1797854520000` §2 — unchanged by this plan.
- Only coordination point: **migration numbering**. `0029` (worktree),
  `0030` (`require_green_ci`) and `0031` (`run_events`) are taken, so
  X1 takes `0032` and H2's project-map migration moves to `0033` (the
  "renumber if another pair lands first" convention in
  `1797854520000` §2.2 applies).
- No other interface: X1 touches `chat/` + `documents/routes.rs` +
  `app-sidebar.js`; H2 touches `sandboxes/` + `nagent-support` +
  `local_exec`. They can land as two commits in either order.

## 5. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | migration `0029` + repo methods + 3 route extensions + unit tests (both engines) | S–M | none |
| 2 | sidebar search input + archive/unarchive UI | S–M | phase 1 |
| 3 | in-session filter bar + server full-history search | S | phase 1 (server part), 1791234616248 A4 for the UX pattern |
| 4 | H2 per plan `1797854520000` | M | none (numbering note above) |
| 5 | docs (`docs/ui_features.md` §4.1, `docs/architecture.md` chat routes) + e2e | S | phases 1–3 |

## 6. Invariants (never regress)

- Every route stays behind `RequireAuth`; mutations keep CSRF
  (`check_csrf`); every repo call stays `for_user`-scoped; a foreign
  session id is an **indistinguishable 403/404** — extend
  `tests/chat_sessions_cross_user_e2e.rs` to the new routes/params.
- Search terms are user input: never logged, never in audit rows; no
  message content in logs or audit (AGENTS.md §6 spirit — bodies stay
  in the DB). LIKE wildcards in `q` are escaped; `q` length-capped.
- Runtime `sqlx::query` only (no compile-time macros), engine-portable
  SQL in a single up/down pair (0028 pattern), zero-warning build,
  `cargo fmt`, `clippy`, `cargo audit` clean (AGENTS.md §2).
- JS/CSS/HTML: zero comments; English-only UI strings (§1);
  `[hidden]` and Vue mount-point traps respected (AGENTS.md §8).
- Archive ≠ delete: archived sessions keep their messages, stay
  bindable (`touch_and_verify` unchanged), and simply leave the
  default list; no auto-archive policy in v1 (manual only).
- English-only content (§1); docs synced in the same commit (§5);
  existing e2e suites stay green.

## 7. Open questions

1. Session-list search matches titles only in v1 — cross-session
   **message** search later (could reuse `nagent_support::bm25` over
   `chat_messages`)? (Recommend: yes as follow-up, not v1.)
2. Auto-archive policy (e.g. sessions idle > 90 days archived by the
   scheduler)? (Recommend: out of v1; manual archive only, the flag is
   there when a policy lands.)
3. Should archived sessions be excluded from `latest_for_user`
   (`chat_sessions.rs:121`) so a scheduled run does not resume an
   archived chat? (Recommend: yes — one-line filter, but verify no
   scheduler test depends on it.)
4. H2 cache in DB (`0030`) vs in-memory `ttl_map` — already decided
   "recommend DB" in `1797854520000` §6.1; confirm at implementation.
