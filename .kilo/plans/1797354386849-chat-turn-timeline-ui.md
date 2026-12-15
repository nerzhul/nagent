# Plan — chat turn timeline UI: visible inter-tool narration, per-tool widgets, modern reasoning pill

> **Status: implemented 2026-12-15** (phases 1–7 landed together, uncommitted at
> the time of writing). Motivation: the
> 2026-12-15 session screenshot shows the current behaviour — the model's
> narration between tool calls ("…je le lis par fenêtres :") is streamed,
> then silently swallowed into the collapsed Reasoning pill, and the 19 tool
> calls render as a flat list inside one collapsed "19 tools used" footer.
> Target UX: a Mistral-Le-Chat / Kilo-Code-style **turn timeline** — ordered
> blocks (text → tool card → text → tool card → answer), reasoning as its
> own collapsible pill fed only by the real `delta.reasoning` channel, and
> rich per-tool widgets inline in the flow.
>
> **Implementation notes** (what actually landed, per phase):
>
> - **Phase 1** — `chat/turn-blocks.js` (pure-DOM block API:
>   `ensureTurnBlocks` / `appendTurnChild` / `currentTextBlock` /
>   `closeTextBlock`); the streaming bubble's children live in a stable
>   `.turn-blocks` container, text deltas render into the current
>   `.turn-block--text` only (`applyMarkdownBlock` / block-targeted
>   `scheduleMarkdownRender`); `tool_call` closes the text block before
>   the card, `tool_result` closes the round. Verified by
>   `scripts/verify-turn-blocks.ts` (Deno, 6 tests).
> - **Phase 2** — the client narration→reasoning reflow
>   (`mountSettledReasoning` + `reflowNarration`) is deleted; the pill is
>   fed only by `delta.reasoning`. Server: `split_persisted_turn` no
>   longer lumps narration into `chat_messages.reasoning` (answer + real
>   trace only; the narration survives as blocks, phase 4).
> - **Phase 3** — `ToolCard` Vue component + `mountToolCard` replace
>   `ToolEntry` on the live path: inline cards at arrival positions,
>   status visuals (spinner+shimmer / ✓ / ✗ / dimmed / amber), capped
>   result preview (~2 KB / 40 lines) with "Show more", per-tool SVG
>   icon map (`TOOL_ICON_SVG` + `toolIconSvg`, emoji fallback), extended
>   `describeTool` (local-fs, `github_*`, `search_tools`); the
>   `🛠 N tools ▾` chip heads the timeline and collapse-all toggles.
>   `ToolsFooter`/`ToolEntry` remain for legacy rows only.
> - **Phase 4** — migration `0043_chat_message_blocks`
>   (`message_id, ordinal, kind, payload` + `user_id`/`session_id`
>   ownership, composite PK), `nagent-db::chat_message_blocks`
>   repository, tool-loop persistence (`build_turn_blocks` + write after
>   `append_or_get`), `GET …/messages` returns `blocks` per assistant
>   message, client renders the block timeline (view) with legacy-row
>   fallback. e2e: `tests/chat_turn_blocks_e2e.rs`.
> - **Phase 5** — `sse_round_event` (`event: round` frames at every round
>   boundary, 1-based `index`) + `tool_call` payload field `round`
>   (replaces the unused `index`); the live bubble commits each text
>   block from its `round` frame so live == persisted by construction.
> - **Phase 6** — `.turn-blocks` left rail + streaming shimmer on the
>   active text block; card/spinner/status CSS (theme-token based, dark
>   theme included); `--tool-pending` no longer hides the timeline.
> - **Phase 7** — `scripts/verify-turn-blocks.ts`,
>   `tests/chat_turn_blocks_e2e.rs` (incl. round-frame assertions),
>   sse unit tests, `docs/ui_features.md` §4.6 rewrite +
>   `docs/architecture.md` sync. The `§7` open questions were resolved
>   with the recommended options (new table; headers visible / bodies
>   collapsed; narration as plain text; one pill per turn = one
>   reasoning block per turn).

## 1. Measured today (why this plan exists)

Root cause of most symptoms: **`applyMarkdown` rewrites the whole bubble**
(`static/chat/render.js` `applyMarkdown`: `bubbleEl.innerHTML = markdownToHtml(text)`
on every streamed delta via `scheduleMarkdownRender`). Every non-text child
(tool entries, approval cards, reasoning pill, weather cards) is wiped and
re-attached afterwards, so anything that must interleave with the text has
to live "somewhere stable" — which is why tools are parked in a single
collapsed footer instead of inline:

- Live stream (`static/chat/stream.js`): content deltas accumulate into
  `currentRound`; on `tool_result` / `finish_reason` the round is pushed to
  `roundContents`. `tool_call` events append entries to one
  `<details class="chat-message__tools-summary">` footer
  (`tools.js` `ensureToolsFooter` / `appendToolBubble`) — order vs. the text
  is lost. At finish, all rounds except the last are reflowed into a
  collapsed reasoning pill (`mountSettledReasoning`) — the inter-tool
  narration disappears from view.
- Server persistence mirrors the same split: `split_persisted_turn`
  (`llm/tool_loop.rs:2599`) stores the last round as `chat_messages.content`
  and narration + `delta.reasoning` trace as `chat_messages.reasoning`
  (`round_texts` collected at `tool_loop.rs:701`, pushed at `:977`,
  persisted at `:1263`). Two implementations of the same split (client
  reflow + server split) = drift risk — commit `c7717a3` already fixed one
  such divergence.
- Reload render (`static/chat-messages-view.js`): one bubble per assistant
  message = `ReasoningDetails` (collapsed) + `Markdown` + `ToolsFooter`
  (collapsed) + approval/weather/todo/story widgets. Tool results join via
  `GET /v1/chat/session/:sid/tool_events` (`chat/messages.rs:359`
  `tool_events_handler`, merged in `server-sync.js:160-250` and
  `messages.js:40-139`).
- Widgets today: `ToolEntry` (`static/vue-components.js:181`) is a
  `<details>` row — icon, mono name, duration, caption; body = args `<pre>`
  + raw result `<pre>`. `ToolsFooter` (`:224`) wraps the flat list.
  Reasoning pill: `static/chat/reasoning.js` `createLiveReasoningBlock`
  (live last-line label, force-collapsed when a tool round starts via
  `setAssistantToolPending`). Styles: `style.css:2523-2630` (tools),
  `style.css:5101+` (reasoning).

## 2. Target UX — the turn as a timeline of blocks

```
┌ assistant turn ─────────────────────────────┐
│ ▾ Thinking… 3s            (collapsible,  │  ← only real delta.reasoning
│   live last-line label)                     │
│                                             │
│ Je relis le plan… (~40 Ko, par fenêtres)   │  ← text block, markdown, always visible
│                                             │
│ ┌─ tool card ────────────────────────────┐  │
│ │ 🔍 local_read_file   0.2s   path…  [▾]│  │  ← inline card: icon, name, caption,
│ │   args (capped) / result (capped)     │  │     status, spinner while pending
│ └───────────────────────────────────────┘  │
│ ┌─ tool card ────────────────────────────┐  │
│ │ 🛠 local_grep          3.7s   pattern…  │  │
│ └───────────────────────────────────────┘  │
│ …                                           │
│ Final answer markdown…                      │
│ [ N tools ▾ ]  (compact summary chip)      │
└─────────────────────────────────────────────┘
```

Rules:

1. **Text between tool calls stays visible** as ordinary markdown blocks.
   Never moved into the reasoning pill. The pill carries only
   `delta.reasoning` (plus, during a transition window, legacy
   narration-in-content rows — see §4 phase 4).
2. **Each tool call is its own inline card** at its arrival position in the
   timeline: header row (per-tool icon, mono name, humanized caption from
   `describeTool`, status — spinner / ✓ / ✗ / ⏸ / needs-approval — and
   duration chip), collapsible body (capped args JSON + capped result
   preview with "show more"). Rich widgets (weather, todo, story preview,
   link preview) render inside/next to the card instead of raw `<pre>`.
3. **Approval cards** stay in the timeline at the tool's position
   (restyled to match the cards).
4. A compact **"N tools ▾" chip** on the turn header can collapse/expand
   all tool cards; default = headers visible, bodies collapsed.
5. Live streaming must produce exactly the same block sequence as a reload —
   single source of truth, see §4 phase 5 (server-emitted round frames).

## 3. Phasing

| Phase | Content | Effort | Depends on |
| --- | --- | --- | --- |
| 1 | Streaming bubble block skeleton — stop wiping the whole bubble; stable `.turn-blocks` container; `applyMarkdown` renders into the current text block only | M | none |
| 2 | Narration visibility — drop the narration→reasoning reflow (live + server) | S | 1 |
| 3 | Tool card widget redesign (`ToolCard`) + approval card restyle + per-tool icons/captions + rich widgets inside cards | M | 1 |
| 4 | Persistence: per-turn ordered blocks (migration `0043`), server persists `round_texts`; reload renders blocks; back-compat synthesis for old rows | M | 2 |
| 5 | SSE contract: `round` frames + `tool_call.round` index; client consumes frames for live and reload | M | 1, 4 |
| 6 | Visual pass in `style.css` (timeline rail, cards, spinner, status colors, dark theme) | S–M | 3 |
| 7 | Tests (Deno verify script + Rust e2e) and docs (`docs/ui_features.md`, `docs/architecture.md`) | S | 4, 5 |

## 4. Design per phase

### Phase 1 — block skeleton (kills the root cause)

- The streaming bubble gets a stable structure: `assistantEl` →
  `.turn-blocks` container. Text deltas render into the **current**
  `.turn-block--text` element only; `applyMarkdown`/`scheduleMarkdownRender`
  take a target block, not the bubble. All other children (reasoning pill,
  tool cards, approval cards, widgets) are appended to `.turn-blocks` in
  arrival order and are never wiped.
- `stream.js`: on `tool_call` close the current text block, append the
  tool card, open a fresh text block for subsequent deltas (a round's
  text and its tool calls interleave correctly). On `tool_result` /
  `finish_reason` close the block. `roundContents`/`reflowNarration`
  machinery is deleted (phase 2).
- All `applyMarkdown` call sites switch to block targets: stream loop,
  AbortError path, weather finalize (`tools.js`
  `finalizeAssistantForToolResult`), `render.js` exports.

### Phase 2 — narration stays visible

- Client: remove the `mountSettledReasoning(narration)` reflow in
  `stream.js`; reasoning pill is fed only by `delta.reasoning`
  (`createLiveReasoningBlock`), settled on first content delta as today.
- Server: `split_persisted_turn` no longer lumps narration into
  `reasoning`; per-round structure goes to the new blocks column (phase 4).
  `chat_messages.content` keeps the final answer for the L7 wire rebuild
  (unchanged contract), `reasoning` keeps only the real trace.

### Phase 3 — tool cards

- New `ToolCard` component in `vue-components.js` replacing `ToolEntry` as the
  timeline unit; keep the `ToolsFooter` summary chip (`N tools ▾` +
  collapse-all toggle) as a slim header row on the turn, not as the container.
- State → visual: `pending` = spinner + shimmer, `approved` = ✓ green,
  `errored` = ✗ red with error excerpt, `denied`/`dropped` = dimmed,
  `needs-approval` = amber + the approval card inline.
- `text.js`: extend `toolIcon(name)` to a per-tool SVG icon map (fallback
  emoji); `describeTool` gains the top ~8 tools actually used with local fs
  (`local_read_file` → path + line window, `local_grep` → pattern + match
  count, `local_exec` → argv joined, `local_list_files`/`local_find` →
  glob/pattern, `github_*`, `web_fetch` → URL…).
- Body: args `<pre>` capped (existing cap), result preview capped
  (~2 KB / 40 lines) with expand; `content_full` stays in
  `chat_tool_events` — the UI shows the capped summary only.
  **AGENTS.md §6 invariant:** no credential may appear in args/result
  previews — keep the server-side redaction/capping exactly as today; do not
  widen what is displayed.
- Rich widgets (`get_weather`, `todo_write`, `shortcut_create_story` preview,
  link preview) mount inside the card area; `nagent:todo-updated` event
  flow unchanged.

### Phase 4 — persistence & reload parity

- Migration `0043_chat_message_blocks`: new table
  `chat_message_blocks(message_id, ordinal, kind, payload)` —
  `kind ∈ text | reasoning | tool`; `tool` payload carries `tool_call_id`
  (joins `chat_tool_events`), text/reasoning carry the string.
  `chat_messages` columns stay (wire rebuild L7 + old clients untouched).
- Server (`tool_loop.rs`): persist `round_texts` + per-round reasoning into
  blocks at turn end (`:1263` area), in order; tool blocks reference the
  `chat_tool_events` rows created during the turn. `split_persisted_turn`
  shrinks to "answer = last round" for the legacy `content` column.
- API: `GET /v1/chat/session/:sid/messages` responses gain a `blocks`
  array per assistant message (new field, additive); old rows without
  blocks get synthesized blocks client-side: `[reasoning?, text,
  ...tool_cards]` — i.e. today's render, so nothing regresses on old
  sessions.
- Client: `server-sync.js` + `messages.js` merge logic builds
  `m.blocks` (from server, or synthesized from `reasoning`/`content`/
  `tool_calls`/`tool_results`); `chat-messages-view.js` renders blocks in
  order inside the bubble (the bubble itself becomes a plain container;
  `Markdown` component per text block, `ReasoningDetails` per reasoning
  block, `ToolCard` per tool block).

### Phase 5 — SSE contract (single source of truth for live == reload)

- New frames, additive (old clients ignore unknown `event:` names):
  - `event: round` — `{"index": n, "kind": "text"|"reasoning", "text": "…"}`
    emitted at each round boundary (in addition to the streamed deltas).
  - `tool_call` payload gains `"round": n`.
- The client can then render the timeline from frames alone; the deltas
  remain for incremental paint. Server emits `round` frames from
  `round_texts` / `reasoning_trace` in `tool_loop.rs`, so live and persisted
  are the same data by construction (kills the client/server split drift
  that produced `c7717a3`).

### Phase 6 — visual pass

- `style.css`: `.turn-blocks` column with a subtle left rail on assistant
  turns; tool cards as rounded cards with `var(--…)` tokens (check existing
  theme vars; dark theme already supported); spinner keyframes; status
  colors; streaming shimmer on the active text block; reasoning pill
  restyle (live progress label kept).
- AGENTS.md §8 traps respected: `#chat-messages` is a Vue mount point —
  any new container rendered by the view goes in the
  `chat-messages-view.js` template; imperative live-stream writes go into
  the `streamEl` div only. Every new `hidden`-toggled element with an
  author `display` rule needs its own `#id[hidden]` entry in `style.css`.
- Zero comments in JS/CSS/HTML (AGENTS.md §4 / user rule).

## 5. Bug-prone areas to preserve (invariants)

- `round_paused` / approval flow (`tools.js` `applyRoundPaused`,
  `sendPermissionDecision` → `[APPROVE:…]` sentinel → `streamReply`) must keep
  working; e2e `tests/round_halts.rs` + `tool_permissions_e2e.rs` stay
  green. Pending entries must still be findable by
  `[data-tool-id]` selectors used across `tools.js` / `stream.js`.
- TTS (`tts.feed` on content deltas), link preview, todo popover
  (`nagent:todo-updated`), weather finalize — all query elements inside the
  assistant bubble; they keep working as long as class names stay.
- `tests/static_assets.rs` enumerates/validates static files — register
  any new JS module in `index.html` and keep the test updated.
- Fork/export (`chat-fork-core.js` `toWireMessages`, `computeForkPrefix`)
  reads `tool_calls`/`tool_results` from history — keep those fields
  populated exactly as today.
- Edit/regenerate (`render.js` `commitEditById`, `regenerateLastAssistant`)
  rebuild from history — unchanged.
- Queue (`outbox-core.js` / `queue.js`) untouched.

## 6. Tests

- `scripts/verify-turn-timeline.ts` (Deno, same pattern as
  `verify-todo-widget.ts`): live stream with interleaved text/tool/text →
  block order; narration block visible after finish (regression: not in
  the reasoning pill); reload from persisted `blocks` renders the same
  order; collapse-all chip; approval card inline; `[hidden]` CSS entries
  present; cross-user isolation of `tool_events`.
- Rust e2e `crates/nagent-server/tests/chat_turn_blocks_e2e.rs`: multi-round
  turn persists blocks in order + legacy columns still filled; messages
  endpoint returns `blocks`; old row without blocks → endpoint omits `blocks`
  and the client synthesizes (asserted in the Deno script); `0043`
  migration up/down.
- Unit: `split_persisted_turn` replacement (answer extraction) in
  `tool_loop.rs` tests; SSE `round` frame serialization in `nagent-llm/src/sse.rs`.
- Full gate per AGENTS.md §2: `cargo fmt`, `cargo build --all-targets` zero
  warnings, `cargo clippy`, `cargo audit`, `cargo test`.

## 7. Open questions

1. Blocks storage: new table `chat_message_blocks` (recommended — queryable,
   no JSON parsing in sqlx) vs a `rounds` JSON column on `chat_messages`.
2. Default collapse: tool card bodies collapsed, headers always visible
   (recommended, Mistral-like) vs whole group collapsed (Kilo-like) with
   the "N tools ▾" chip as the only visible artifact?
3. Narration-in-content models (no think channel): show the inter-tool
   text as plain text (recommended) or with a subtle "thinking out loud"
   tint until the answer arrives?
4. Keep `delta.reasoning` and narration in **separate** pills per round
   (recommended: one pill per reasoning block), or merge all reasoning of
   the turn into one pill?

## 8. Risks

- The `applyMarkdown` innerHTML wipe is load-bearing today for several
  re-attach paths; phase 1 must land first and be verified by the Deno
  script before phases 2–3 build on it.
- Live/reload drift: mitigated by phase 5 (server-emitted round frames);
  until then, do not change `split_persisted_turn` semantics without the
  matching client change in the same commit.
- Large turns (the screenshot's 23 tools): render capped previews only;
  `chat_tool_events.content_full` stays server-side; no unbounded DOM.
