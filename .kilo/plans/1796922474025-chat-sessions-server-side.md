# Server-side chat sessions — authoritative storage, live streaming unchanged

Status: **phases 0–2 implemented 2026-12-10** (uncommitted; phase 2
item 3 server-side context rebuild still deferred on open question 2).
Anchors verified against HEAD `93be99e`. Companion:
roadmap `1796658886857` (item L7, §3.3 item 5 `output.chat_session`,
H6) — this plan is the concrete migration behind "L7: chat_sessions
rework".

Goal: make the **server the single source of truth** for chat sessions
and messages, so the browser's localStorage stops being authoritative
and the client stops pushing results to the server after the fact —
while the SSE streaming path (`POST /v1/chat/completions`) keeps
rendering deltas live, unchanged.

## 0. Measured today (why this plan exists)

- The browser owns the truth: session list, per-session history, active
  session and model all live in localStorage
  (`static/chat-sessions.js` `SESSIONS_KEY` / `historyKey(id)` /
  `loadSessions()` / `loadHistory()`); `loadSessionIntoStore`
  (`static/chat/messages.js:26`) reads `loadHistory(sessionId)`.
- The server tables `chat_sessions` / `chat_messages` are **write-only
  from the client's side**: `POST /v1/chat/session` (mint,
  `static/chat/server-session.js`), one-shot migration
  (`migrateAllSessionsToServer`, `static/chat/server-sync.js:104`),
  `POST .../messages` for the user message at send time
  (`static/chat/render.js:453`) and for the assistant message **at
  stream end** (`static/chat/stream.js:401`), PATCH/DELETE on edit.
  No frontend code ever GETs messages or the session list (the only
  chat GET is `static/sandboxes-view.js:484`, which reads the sandbox
  binding of a session).
- Server-side, `chat_messages` is read only by its own routes
  (`chat/messages.rs`); neither `llm/proxy.rs` nor `llm/tool_loop.rs`
  reads it. The LLM context is sent by the client in the
  `POST /v1/chat/completions` body (`static/chat/stream.js` builds
  `body.messages` from local history).
- The only server-side write to `chat_messages` outside those routes is
  `deliver_chat_report` (`blueprints/routes.rs:678-717`): a finished
  scheduled run with `report = "chat_session"` is posted as an
  assistant message into the user's latest session — the precedent for
  server-side appends.
- Consequences today: an assistant reply is persisted **only if the
  SSE stream completes client-side** (laptop closed mid-stream → reply
  lost everywhere); the history is invisible to blueprint runs /
  external agents; one `X-Chat-Session-Id` per browser conflates after
  fork (roadmap §1.2 pain point 5).

## 0.1 Existing seams (verified anchors at `93be99e`)

| Concern | Anchor |
| --- | --- |
| Session mint + `(user, session)` binding | `POST /v1/chat/session` → `chat/sessions.rs:159` `mint_handler`; `X-Chat-Session-Id` re-verified per request (`chat/sessions.rs:8-22`, `llm/client.rs:22`, `llm/proxy.rs:125`) |
| Message CRUD routes | `documents/routes.rs:68` `build_chat_session_router`, routes at `:77-105`: `GET/POST /v1/chat/session/:sid/messages`, `PATCH/DELETE .../messages/:mid`, `POST .../regenerate`, `POST .../fork`; handlers in `chat/messages.rs` (`list_handler:266`, `append_handler:284` — verifies session, CSRF on mutations) |
| DB repo | `nagent-db/src/chat_messages.rs`: `NewMessage { id, role, content, model, reasoning }` (`:87`), `list` (`:142`), `get` (`:153`), `append` (`:172`); `nagent-db/src/chat_sessions.rs`: `bind`, `touch_and_verify`, `latest_for_user` (`:106`) — **no `list_for_user` yet** |
| Tool loop | `llm/proxy.rs:688` spawns `run_tool_loop`; final assistant entry assembled at `llm/tool_loop.rs:892` (`messages.push(assistant_entry)`); tool results pushed as `role: "tool"` messages |
| Completions body | `llm/proxy.rs:572` `body_for_loop` built from the client-sent body |
| Frontend write path | `static/chat/server-sync.js` (`appendMessageToServer`, `editMessageOnServer`, `migrateSessionToServer`), `static/chat/server-session.js`, `static/chat/stream.js:401`, `static/chat/render.js:453` |
| Frontend read path (to flip) | `static/chat-sessions.js` (`loadSessions`/`loadHistory`), `static/chat/messages.js:26` `loadSessionIntoStore` |
| Feature flag | `GET /api/features` `chat_messages` (`http/features.rs:166-170`), gated on `state.chat_messages.is_some()` (`state.rs:248`) |
| Test builder | `testing.rs` pairs `chat_sessions` + `chat_messages` when both are set |

## 0.2 Phase 0 — cross-user read protection (implemented 2026-12-10)

At connect time the browser mints a session (`POST /v1/chat/session`)
and later reads its binding (`GET /v1/chat/session/:sid` for the
sandbox attach, `sandboxes-view.js:484`). Guarantee: **no
authenticated user can read or mutate another user's session.** Every
chat route re-verifies the `(user, session)` binding first
(`verify_session` → `touch_and_verify`, SQL `WHERE id = ? AND
user_id = ?` in `nagent-db/src/chat_sessions.rs`), every repo read is
`for_user`-scoped, and a foreign or missing session is
indistinguishable from outside (`403 "forbidden"`, same shape as
`MessageError::NotOwned`). The new `GET /v1/chat/sessions` list route
(phase 1 item 4) must be `for_user`-scoped (`WHERE user_id = ?`) —
never a global list. E2e contract:
`crates/nagent-server/tests/chat_sessions_cross_user_e2e.rs` — user B
gets 403 with a content-free body on A's `GET/POST .../messages`,
`PATCH/DELETE .../messages/:mid`, `fork`, `regenerate`;
unauthenticated calls get 401; B's own session mints, appends and
lists normally.

## 1. Phase 1 — server persists at turn boundaries (streaming untouched) — **implemented 2026-12-10**

Persistence happens once per message at turn boundaries, never per
token; the SSE stream to the browser is byte-for-byte what it is today.

1. **Idempotent append by client id.** DONE:
   `ScopedChatMessages::append_or_get` (upsert `ON CONFLICT(id) DO
   NOTHING` + re-select) in `nagent-db/src/chat_messages.rs` (sqlite +
   postgres); `AppendRequest` gained `id: Option<Uuid>` and
   `append_handler` uses `append_or_get` when present. E2e:
   same id twice → one row (`chat_sessions_cross_user_e2e.rs`).
2. **Server stores the user message at turn start.** DONE:
   `llm/proxy.rs::chat_completions` upserts the last `role: "user"`
   message from the (post-permission-intercept) body when
   `X-Chat-Session-Id` is bound and `AppState.chat_messages` is wired;
   best-effort (logged, never fails the turn).
3. **Server stores the assistant message at turn end.** DONE:
   `run_tool_loop` takes a new `chat_messages:
   Option<ScopedChatMessages>` param; on the "conversation complete"
   path it appends the assistant message and emits a
   `message_saved { message_id }` SSE frame (`llm/sse.rs`:
   `sse_message_saved_event`) before `[DONE]`. The loop is spawned
   detached, so the write lands even if the browser disconnected
   mid-stream. NOTE: only `user`/`assistant` roles are persisted —
   the `chat_messages.role` CHECK forbids `tool`, and there is no
   `tool_calls` column yet (see open question 2).
4. **New session-list route.** DONE: `list_for_user` in
   `nagent-db/src/chat_sessions.rs` (both engines, `ORDER BY
   last_seen_at DESC LIMIT ?`) + `GET /v1/chat/sessions`
   (`chat/sessions.rs::list_handler`, registered in
   `build_chat_session_router`), `for_user`-scoped, returning id /
   created_at / last_seen_at / llm_provider / sandbox_id. E2e: list is
   per-user, 401 unauthenticated.
5. **Client stops pushing.** DONE: the `appendMessageToServer` calls
   at `stream.js` (assistant, ex-:401) and `render.js` (send,
   ex-:453) are removed; PATCH/DELETE for edit/delete stay (user
   actions). `migrateAllSessionsToServer` stays as the one-shot
   bootstrap.

## 2. Phase 2 — read path flips to the server — **implemented 2026-12-10**

1. **UI session id == server session id.** DONE: session records no
   longer carry a separate `serverId`; the id minted by
   `POST /v1/chat/session` is the UI id itself
   (`chat/sessions.js::newSession` / `initChatSessions`,
   `chat/server-sync.js::mintServerSession` / `currentServerSid`).
   The per-browser single-session conflation is gone entirely
   (roadmap pain point 5). `chat/server-session.js` (the old
   localStorage-backed single-id module) is deleted.
2. **No localStorage for chat at all.** DONE: `chat-sessions.js`
   keeps only an in-memory cache (`sessionsCache` / `historyCache` /
   `activeId`); the old `SESSIONS_KEY` / `ACTIVE_KEY` /
   `historyKey(id)` / legacy-migration code is removed (no
   retro-compat — pre-change local histories are dropped).
   `welcome.js` reads only `__nagentSessionListSnapshot`. Only
   non-chat prefs stay local (`nagent.chat.model`, TTS, location…).
3. **Open a session loads from the server.** DONE:
   `loadSessionIntoStore` awaits
   `server-sync.js::ensureHistoryFromServer` (GET `…/messages`, once
   per session per page lifetime), so the store is built from server
   rows; in-page reloads reuse the cache (keeps tool rows, which the
   server does not persist). Boot: `initChatSessions` GETs
   `/v1/chat/sessions`, activates the most recent session or mints
   one. Rename/delete/title: `PATCH /v1/chat/session/:sid/title` +
   `DELETE /v1/chat/session/:sid` (migration 0028 adds
   `chat_sessions.title`; the proxy derives it via
   `set_title_if_empty` on the first persisted user message, and
   the client pushes `deriveTitle` on the first user bubble).
   Fork adopts the server-returned id as the new UI id. E2e:
   `tests/chat_sessions_cross_user_e2e.rs` (rename/delete/title
   scoping + validation).
4. **LLM context rebuilt server-side**: NOT DONE — deliberately
   deferred until `tool_calls` are persisted (open question 2);
   rebuilding from `chat_messages` today would drop tool-call turns
   from the model context. The client-sent body remains the context
   source for now; the server copy is complete and authoritative for
   storage/read.
5. **Fork**: copies the prefix server-side (`fork_handler`); the
   forked UI session adopts the new server id (see 1).

## 3. Phase 3 — resume / reattach (with H6)

- On reconnect, the client GETs the messages; if the last user message
  has no assistant reply yet, the UI shows "turn in progress" and can
  reattach via the async run API (H6) or simply reload. Mid-turn delta
  replay is explicitly out of v1 — deltas stay ephemeral.

## 4. Invariants (never regress)

- Every route/handler stays behind `RequireAuth`, per-`(user, session)`
  binding re-verified (`verify_session`), CSRF on all mutations,
  `for_user` scoping everywhere; cross-user access is an
  indistinguishable 403, never a leak (phase 0 contract:
  `tests/chat_sessions_cross_user_e2e.rs`).
- Optimistic concurrency on edits via the existing `version` field.
- Audit rows carry ids/roles/outcomes only — no message content in
  logs or audit (AGENTS.md §6 spirit; message bodies stay in the DB).
- `GET /api/features` `chat_messages` flag still gates mounting; the
  whole migration is a no-op when the subsystem is off.
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); e2e suites (`round_halts.rs`, `tool_permissions_e2e.rs`,
  voice) stay green; new e2e coverage for: idempotent append (same id
  twice → one row), server-side assistant persist on simulated client
  disconnect, read-path flip, fork copy.
- Docs synced in the same commit as the code (AGENTS.md §5):
  `docs/architecture.md` (chat subsystem description),
  `docs/integrations/` chat docs if any, README curl examples if the
  completions contract changes.
- English-only content (AGENTS.md §1).

## 5. Open questions

1. ~~Keep accepting client-sent history on bound sessions…~~ — resolved:
   client-sent history stays as the LLM context source until open
   question 2 lands; storage/read are server-side already.
2. Persist `role: "tool"` messages and assistant `tool_calls` (needs a
   migration widening the `role` CHECK + a `tool_calls` column);
   required before phase 2 item 3 (server-side context rebuild) can
   be enabled. Until then, only `user`/`assistant` rows are stored.
3. ~~Session title server-side~~ — resolved 2026-12-10: migration
   0028 adds `chat_sessions.title`, the list route returns it,
   `PATCH /v1/chat/session/:sid/title` renames (1..=200 chars,
   CSRF, `for_user`-scoped 404 on foreign/unknown), and the proxy
   derives it from the first user message via `set_title_if_empty`;
   the client mirrors `deriveTitle` on the first user bubble.
