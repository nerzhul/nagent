# Server-side chat sessions — authoritative storage, live streaming unchanged

Status: **phases 0–2 implemented and committed in `fa4b687`**
(2026-12-10 work, committed 2026-12-21). Only the items below remain.
Companion: roadmap `1796658886857` (item L7, §3.3 item 5
`output.chat_session`, H6).

What landed in `fa4b687` (removed from this plan): cross-user read
protection (indistinguishable 403, e2e
`tests/chat_sessions_cross_user_e2e.rs`), idempotent
`append_or_get`, server-side persist of the user message at turn start
(`llm/proxy.rs`) and of the assistant message at turn end with a
`message_saved` SSE frame (`llm/tool_loop.rs`), `GET
/v1/chat/sessions`, UI session id == server session id, no
localStorage for chat at all (in-memory cache only, no retro-compat),
`chat_sessions.title` (migration 0028) with
`PATCH /v1/chat/session/:sid/title` + `DELETE /v1/chat/session/:sid`
+ proxy-side `set_title_if_empty`, server-side fork, messages loaded
from `GET …/messages` on first open.

Also landed in the 2026-12-22 follow-up commit to `fa4b687` (removed
from the backlog here): the reload fix — `featuresReady()` awaited
before any history load (the `/api/features` fetch is async, so the
first `renderHistory` used to see `chat_messages: false` and render an
empty view; a send in that window built the LLM context from the cache
alone), `loadHistoryFromServer` merges server rows with local-only
rows (server wins on shared ids) instead of overwriting, `streamReply`
awaits `ensureHistoryFromServer` before slicing `earlier`, and the URL
hash syncs on session switch; plus the client-sent message `id`
stripped from the upstream body in `llm/proxy.rs`, and the
concatenated multi-round assistant text persisted whole
(`persisted_assistant_text` in `llm/tool_loop.rs`) instead of only the
last round.

## Remaining work

1. **LLM context rebuilt server-side** (was phase 2 item 3): rebuild
   the loop context from `chat_messages` instead of the client-sent
   body. Blocked on persisting `role: "tool"` rows and assistant
   `tool_calls` (open question below) — rebuilding today would drop
   tool-call turns from the model context.
2. **Phase 3 — resume / reattach (with H6):** on reconnect, GET the
   messages; if the last user message has no assistant reply yet, the
   UI shows "turn in progress" and can reattach via the async run API
   (H6) or simply reload. Mid-turn delta replay is explicitly out of
   v1 — deltas stay ephemeral.

## Invariants (never regress)

- Every route/handler stays behind `RequireAuth`, per-`(user, session)`
  binding re-verified (`verify_session`), CSRF on all mutations,
  `for_user` scoping everywhere; cross-user access is an
  indistinguishable 403, never a leak (`tests/chat_sessions_cross_user_e2e.rs`).
- Optimistic concurrency on edits via the existing `version` field.
- Audit rows carry ids/roles/outcomes only — no message content in
  logs or audit (AGENTS.md §6 spirit; message bodies stay in the DB).
- `GET /api/features` `chat_messages` flag still gates mounting; the
  subsystem is a no-op when off (chat then lives only in the
  in-memory per-page cache).
- Zero-warning build, `cargo fmt`, `clippy`, `cargo audit` clean
  (AGENTS.md §2); e2e suites stay green.
- Docs synced in the same commit as the code (AGENTS.md §5).
- English-only content (AGENTS.md §1).

## Open questions

1. Persist `role: "tool"` messages and assistant `tool_calls` (needs a
   migration widening the `role` CHECK + a `tool_calls` column);
   required before the server-side context rebuild above can be
   enabled. Until then, only `user`/`assistant` rows are stored.
