# Plan — S4 cross-session search + U4 session timeline + S6 audit export + U6 smart composer

> Status: proposed 2026-12-22. Plan ID `1798000000001-search-timeline-audit-composer`.
> Self-contained: execute top-to-bottom. Every path, line number, code snippet is exact.
> Target: implementable by a mid-tier LLM with careful reading. Four independent features:
> **S4** (backend + frontend), **U4** (frontend-only), **S6** (backend + frontend),
> **U6** (frontend-only). They can land in separate commits.
>
> Reference: consolidated plan `1797281405596` §3.1 (S4, U4, S6, U6).

---

## Part A — S4: Cross-session message search

### A.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-db/src/chat_messages.rs` | 1483 | `ScopedChatMessages::search` (per-session ONLY, line ~175), `MessageRecord` (36) |
| `crates/nagent-server/src/chat/messages.rs` | 692 | `list_handler` (338, has `?q=` per-session search), `ListMessagesQuery` (324) |
| `crates/nagent-server/src/documents/routes.rs` | 1039 | `build_chat_session_router` (69), messages router at ~116 |
| `crates/nagent-server/src/static/app-sidebar.js` | 359 | `sessionSearch` ref (103), `searchSessionsOnServer` (145, title-only), `filteredSessions` (107) |
| `crates/nagent-server/src/static/index.html` | 2670 | `#chat-session-search` input (99), `#chat-sessions` list (103) |

**What exists**: per-session message search (`GET /v1/chat/session/{sid}/messages?q=...`)
and session-title search (`GET /v1/chat/sessions?q=...`). **What's missing**: searching
message *content* across ALL sessions at once.

**Goal**: `GET /v1/chat/search/messages?q=...` — searches `chat_messages.content` across
all the caller's sessions, returns matches grouped with session title + snippet.
Frontend: extends the existing `#chat-session-search` sidebar input to also show
message-content matches below the session-title matches.

### A.1 Step 1 — DB layer: add cross-session search to `chat_messages.rs`

In `crates/nagent-db/src/chat_messages.rs`, add a new method to `ScopedChatMessages`.
Insert **after** the existing `search` method (after line ~200, before `get`):

```rust
    /// Cross-session content search (S4): case-insensitive `LIKE %q%`
    /// over `content` across ALL the caller's sessions, newest matches
    /// first, capped at `limit`. Returns full [`MessageRecord`]s so the
    /// route layer can join against session titles. The `user_id` scope
    /// is the only ownership gate — no session-binding check needed
    /// since every row already carries `user_id`.
    pub async fn search_all_sessions(
        &self,
        q: &str,
        limit: i64,
    ) -> Result<Vec<MessageRecord>, MessageError> {
        match &self.inner {
            ChatMessages::Sqlite(s) => s.search_all_sessions(self.user_id, q, limit).await,
            ChatMessages::Postgres(s) => s.search_all_sessions(self.user_id, q, limit).await,
        }
    }
```

Then add the SQLite implementation. In the `pub(crate) mod sqlite` block, inside
`impl SqliteChatMessages`, add **after** the existing `search` method:

```rust
        pub async fn search_all_sessions(
            &self,
            user_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, user_id, role, content, model, reasoning, tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = ?1 AND LOWER(content) LIKE ?2 ESCAPE '\\' \
                 ORDER BY ts DESC LIMIT ?3",
            )
            .bind(user_id.to_string())
            .bind(format!(
                "%{}%",
                crate::chat_sessions::escape_like(q.trim())
            ))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }
```

Then add the Postgres implementation. In the `pub(crate) mod postgres` block, inside
`impl PgChatMessages`, add **after** the existing `search` method:

```rust
        pub async fn search_all_sessions(
            &self,
            user_id: Uuid,
            q: &str,
            limit: i64,
        ) -> Result<Vec<MessageRecord>, MessageError> {
            let rows = sqlx::query(
                "SELECT id, session_id, \
                        user_id, role, content, model, reasoning, \
                        tool_calls, ts, ordinal, version \
                 FROM chat_messages \
                 WHERE user_id = $1 \
                   AND LOWER(content) LIKE $2 ESCAPE '\\' \
                 ORDER BY ts DESC LIMIT $3",
            )
            .bind(user_id)
            .bind(format!("%{}%", crate::chat_sessions::escape_like(q.trim())))
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
            rows.into_iter().map(row_to_record).collect()
        }
```

### A.2 Step 2 — HTTP handler: add the cross-session search route

In `crates/nagent-server/src/chat/messages.rs`, add a new handler. Insert
**after** `list_handler` (after line ~380, before `todos_handler` at line 384):

```rust
/// Query parameters of `GET /v1/chat/search/messages` (S4).
#[derive(Debug, Deserialize)]
pub struct SearchMessagesQuery {
    /// Case-insensitive content filter (`LIKE %q%`). Required;
    /// empty / whitespace-only → 400.
    pub q: String,
}

/// `GET /v1/chat/search/messages?q=...` — cross-session message
/// content search (S4). Searches `chat_messages.content` across ALL
/// the caller's sessions. Returns matches with the parent session's
/// title joined in, newest first, capped at 50. The `user_id` scope
/// on `chat_messages` is the only ownership gate — a foreign user's
/// messages are invisible (empty result, never an error).
pub async fn search_all_handler(
    State(state): State<crate::ChatMessagesState>,
    axum::Extension(user): axum::Extension<AuthUser>,
    axum::extract::Query(query): axum::extract::Query<SearchMessagesQuery>,
) -> Result<Response, RouteError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Err(RouteError::BadRequest("q must not be empty".into()));
    }
    let q: String = q.chars().take(200).collect();
    let scoped = state.messages.for_user(user.id);
    let messages = scoped.search_all_sessions(&q, 50).await?;

    // Join session titles for display. Best-effort: a missing title
    // degrades to "New chat" rather than failing the whole search.
    let session_ids: Vec<Uuid> = messages
        .iter()
        .map(|m| m.session_id)
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    let mut titles: std::collections::HashMap<Uuid, String> = std::collections::HashMap::new();
    for sid in &session_ids {
        if let Ok(Some(row)) = state.sessions.get(user.id, *sid).await {
            titles.insert(*sid, row.title.unwrap_or_else(|| "New chat".into()));
        }
    }

    let data: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            let snippet: String = m.content.chars().take(200).collect();
            serde_json::json!({
                "id": m.id.to_string(),
                "session_id": m.session_id.to_string(),
                "session_title": titles.get(&m.session_id).cloned().unwrap_or_else(|| "New chat".into()),
                "role": m.role,
                "snippet": snippet,
                "ts": m.ts.to_rfc3339(),
            })
        })
        .collect();

    Ok(Json(serde_json::json!({ "data": data, "count": data.len() })).into_response())
}
```

Note: verify the exact method name on `state.sessions` for fetching a single session
(check `crates/nagent-server/src/chat/sessions.rs` for the right accessor — it may be
`get`, `get_for_user`, or similar). Adjust the call accordingly.

### A.3 Step 3 — Register the route

In `crates/nagent-server/src/documents/routes.rs`, in `build_chat_session_router`,
find the `messages_router` block (around line 116). Add the new route **before**
the `.with_state(chat_messages)` call:

Find:
```rust
        .route(
            "/v1/chat/session/{sid}/todos",
            axum::routing::get(crate::chat::messages::todos_handler),
        )
        .with_state(chat_messages);
```

Replace with:
```rust
        .route(
            "/v1/chat/session/{sid}/todos",
            axum::routing::get(crate::chat::messages::todos_handler),
        )
        .route(
            "/v1/chat/search/messages",
            axum::routing::get(crate::chat::messages::search_all_handler),
        )
        .with_state(chat_messages);
```

### A.4 Step 4 — Frontend: extend the sidebar search in `app-sidebar.js`

In `crates/nagent-server/src/static/app-sidebar.js`, find the `searchSessionsOnServer`
function (line 145). Add a new function **after** it for message-content search:

```javascript
    async function searchMessagesOnServer(q) {
      try {
        const resp = await fetch(
          `/v1/chat/search/messages?q=${encodeURIComponent(q)}`,
        );
        if (!resp.ok) return [];
        const body = await resp.json();
        return Array.isArray(body?.data) ? body.data : [];
      } catch (_e) {
        return [];
      }
    }
```

Then find the `refreshServerFilter` function (line 157) and the `filteredSessions`
computed (line 107). Add a `messageMatches` ref and extend the search to also
fetch message content matches. Add these near the existing refs (after line 104):

```javascript
    const messageMatches = ref([]);
```

Then modify `refreshServerFilter` to also fetch message matches. Find:
```javascript
    function refreshServerFilter() {
      if (searchDebounce) clearTimeout(searchDebounce);
      searchDebounce = setTimeout(() => {
        const q = sessionSearch.value.trim();
        if (!q || sessions.value.length < SESSION_LIST_CAP) {
          serverFiltered.value = null;
          return;
        }
        void searchSessionsOnServer(q).then((rows) => {
          if (sessionSearch.value.trim() === q) serverFiltered.value = rows;
        });
      }, 150);
    }
```

Replace with:
```javascript
    function refreshServerFilter() {
      if (searchDebounce) clearTimeout(searchDebounce);
      searchDebounce = setTimeout(() => {
        const q = sessionSearch.value.trim();
        if (!q) {
          serverFiltered.value = null;
          messageMatches.value = [];
          return;
        }
        // Always search message content (S4), regardless of session count.
        void searchMessagesOnServer(q).then((rows) => {
          if (sessionSearch.value.trim() === q) messageMatches.value = rows;
        });
        // Title search only kicks in when the local list is capped.
        if (sessions.value.length < SESSION_LIST_CAP) {
          serverFiltered.value = null;
          return;
        }
        void searchSessionsOnServer(q).then((rows) => {
          if (sessionSearch.value.trim() === q) serverFiltered.value = rows;
        });
      }, 150);
    }
```

Then expose `messageMatches` in the return object of `setup()`. Find the return
statement (around line 326) and add `messageMatches` to it:

```javascript
      sessionSearch,
      messageMatches,
      activeSessions,
```

### A.5 Step 5 — Frontend: render message matches in `index.html`

In `crates/nagent-server/src/static/index.html`, find the `#chat-sessions` list
(line 103). Add a message-matches section **after** the `</ul>` that closes
`#chat-sessions` (around line 140, before the archived section):

Find:
```html
        </ul>
        <div class="sidebar-archived" v-if="archivedSessions.length > 0">
```

Insert between them:
```html
        </ul>
        <div class="sidebar-message-matches" v-if="messageMatches.length > 0">
          <p class="sidebar-message-matches-heading">Messages</p>
          <ul class="sidebar-message-matches-list" role="list">
            <li v-for="m in messageMatches" :key="m.id" class="sidebar-message-match">
              <button type="button" class="sidebar-message-match-btn"
                      :title="m.snippet"
                      @click="onMessageMatchClick(m)">
                <span class="sidebar-message-match-session">{{ m.session_title }}</span>
                <span class="sidebar-message-match-snippet">{{ m.snippet }}</span>
              </button>
            </li>
          </ul>
        </div>
        <div class="sidebar-archived" v-if="archivedSessions.length > 0">
```

### A.6 Step 6 — Frontend: add the click handler in `app-sidebar.js`

In `crates/nagent-server/src/static/app-sidebar.js`, inside `setup()`, add the
click handler function. Insert near the other event handlers (e.g. after
`onSwitch`):

```javascript
    function onMessageMatchClick(m) {
      // Switch to the session, then scroll to the message.
      document.dispatchEvent(
        new CustomEvent("nagent:session-switch", { detail: { id: m.session_id } }),
      );
      // After the session loads, scroll to the message. The chat view
      // may need a tick to render; use a short retry loop.
      let attempts = 0;
      const tryScroll = () => {
        const el = document.querySelector(`[data-message-id="${m.id}"]`);
        if (el) {
          el.scrollIntoView({ block: "center", behavior: "smooth" });
          el.classList.add("chat-message--highlight");
          setTimeout(() => el.classList.remove("chat-message--highlight"), 2000);
        } else if (attempts < 20) {
          attempts++;
          setTimeout(tryScroll, 100);
        }
      };
      setTimeout(tryScroll, 200);
      // Clear the search so the sidebar returns to normal.
      sessionSearch.value = "";
    }
```

Also add `onMessageMatchClick` to the return object of `setup()`.

Note: this assumes chat message elements carry a `data-message-id` attribute.
Verify this exists in `chat-messages-view.js` or `chat/render.js`. If not, add
`:data-message-id="m.id"` to the message bubble template in the Vue component
that renders messages.

### A.7 Step 7 — CSS for message matches

Append to `crates/nagent-server/src/static/style.css` (after line 11094):

```css
.sidebar-message-matches { margin-top: 0.5rem; }
.sidebar-message-matches-heading { font-size: 0.7rem; color: var(--fg-mute); text-transform: uppercase; letter-spacing: 0.05em; margin: 0 0 0.25rem; padding: 0 0.5rem; }
.sidebar-message-matches-list { list-style: none; margin: 0; padding: 0; }
.sidebar-message-match { margin: 0; }
.sidebar-message-match-btn { display: flex; flex-direction: column; gap: 0.1rem; width: 100%; padding: 0.3rem 0.5rem; background: transparent; border: none; border-radius: 6px; cursor: pointer; text-align: left; font-family: inherit; }
.sidebar-message-match-btn:hover { background: var(--bg-elev-2); }
.sidebar-message-match-session { font-size: 0.75rem; color: var(--accent); font-weight: 600; }
.sidebar-message-match-snippet { font-size: 0.75rem; color: var(--fg-mute); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chat-message--highlight { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: 6px; transition: outline 0.3s ease; }
```

### A.8 Step 8 — Tests

Add to `crates/nagent-server/tests/chat_messages.rs` (or create a new test file
`crates/nagent-server/tests/chat_search_e2e.rs` following the existing pattern):

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_session_search_finds_messages_across_sessions() {
    // Boot harness — copy the pattern from existing tests in this file.
    // 1. Create two sessions for the same user.
    // 2. Append a message with unique content "needle-xyz" to session A.
    // 3. Append a different message to session B.
    // 4. GET /v1/chat/search/messages?q=needle-xyz
    // 5. Assert: 200, exactly 1 result, result.session_id == session A,
    //    result.snippet contains "needle-xyz".
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_session_search_is_user_scoped() {
    // 1. User A creates a session with message "secret-abc".
    // 2. User B searches for "secret-abc".
    // 3. Assert: 200 with empty data array (not 403, not 404 — invisible).
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_session_search_rejects_empty_query() {
    // GET /v1/chat/search/messages?q=%20%20 → 400.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_session_search_escapes_like_metacharacters() {
    // Append a message with content "100% sure".
    // Search for "%" → must NOT match (LIKE metacharacter escaped).
    // Search for "100%" → must match.
}
```

Note: copy the exact boot/harness pattern from an existing test in
`crates/nagent-server/tests/chat_messages.rs` — the `temp_store`, `boot`,
`Harness` helpers and CSRF header conventions are already established there.

---

## Part B — U4: Session timeline view (frontend-only)

### B.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/index.html` | 2670 | `.chat-header` (420), `#chat-messages` (696), header icon buttons at 433–570 |
| `crates/nagent-db/src/chat_message_blocks.rs` | 516 | `BlockRecord{message_id, ordinal, kind, payload}` — `kind` ∈ `reasoning`/`text`/`tool` |
| `crates/nagent-server/src/chat/messages.rs` | 692 | `list_handler` attaches `blocks` to each message response (line ~365) |

**What exists**: every assistant message carries an ordered `blocks[]` array
(`reasoning`/`text`/`tool`). The chat header has icon buttons (docs, todo, specs,
filter, mode, sandbox, explorer, export, settings). **What's missing**: a condensed
timeline view toggle.

**Goal**: a toggle button in the chat header that switches `#chat-messages`
between the full message view and a condensed timeline — one row per event
(user message, tool call, approval, assistant reply) with timestamp + icon.
Click a row → scrolls to the full message.

### B.1 Step 1 — Add the timeline toggle button in `index.html`

In `crates/nagent-server/src/static/index.html`, find the chat header icon buttons.
Insert a new button **after** `#chat-filter-toggle` (line 487, before `#chat-mode-btn`
at line 495):

Find:
```html
      <button id="chat-filter-toggle" type="button" class="chat-icon-btn"
```

Insert **before** it:
```html
      <button id="chat-timeline-toggle" type="button" class="chat-icon-btn"
              aria-label="Timeline view" title="Toggle timeline view"
              aria-pressed="false">
        <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" focusable="false">
          <path fill="currentColor" d="M4 6h2v2H4V6zm4 0h12v2H8V6zM4 11h2v2H4v-2zm4 0h12v2H8v-2zm-4 5h2v2H4v-2zm4 0h12v2H8v-2z"/>
          <circle cx="19" cy="7" r="1.5" fill="currentColor"/>
          <circle cx="19" cy="12" r="1.5" fill="currentColor"/>
          <circle cx="19" cy="17" r="1.5" fill="currentColor"/>
        </svg>
      </button>
```

### B.2 Step 2 — Add the timeline container in `index.html`

Find `#chat-messages` (line 696):
```html
    <div id="chat-messages" class="chat-messages" aria-live="polite">
```

Insert a timeline container **right after** the closing `</div>` of `#chat-messages`.
First find where `#chat-messages` closes (it's a large block — search for the
matching close). Then insert:

```html
    <div id="chat-timeline" class="chat-timeline" hidden aria-live="off"></div>
```

### B.3 Step 3 — Create `static/chat-timeline.js`

Create a new file `crates/nagent-server/src/static/chat-timeline.js`:

```javascript
import { loadHistory, getActiveId } from "/static/chat-sessions.js";

const $ = (id) => document.getElementById(id);

let timelineOpen = false;

const ICONS = {
  user: "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zm0 2c-4 0-8 2-8 5v1h16v-1c0-3-4-5-8-5z",
  assistant: "M20 2H4a2 2 0 0 0-2 2v18l4-4h14a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2z",
  tool: "M22.7 19l-9.1-9.1c.9-2.3.4-5-1.5-6.9-2-2-5-2.4-7.4-1.3L9 6 6 9 1.6 4.7C.4 7.1.9 10.1 2.9 12.1c1.9 1.9 4.6 2.4 6.9 1.5l9.1 9.1c.4.4 1 .4 1.4 0l2.3-2.3c.5-.4.5-1.1.1-1.4z",
  approval: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-2 15l-5-5 1.41-1.41L10 14.17l7.59-7.59L19 8l-9 9z",
};

function iconSvg(path) {
  return `<svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true" focusable="false"><path fill="currentColor" d="${path}"/></svg>`;
}

function formatTime(ts) {
  try {
    const d = new Date(ts);
    return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  } catch (_e) {
    return "";
  }
}

function buildTimelineRows(messages, toolEvents) {
  const rows = [];
  const toolMap = new Map();
  for (const te of toolEvents || []) {
    toolMap.set(te.tool_call_id || te.id, te);
  }
  for (const m of messages || []) {
    if (m.role === "user") {
      rows.push({
        id: m.id,
        kind: "user",
        icon: ICONS.user,
        label: "You",
        detail: (m.content || "").slice(0, 80),
        ts: m.ts || m.created_at,
      });
    } else if (m.role === "assistant") {
      // One row for the assistant text.
      if (m.content) {
        rows.push({
          id: m.id,
          kind: "assistant",
          icon: ICONS.assistant,
          label: "Assistant",
          detail: m.content.slice(0, 80),
          ts: m.ts || m.created_at,
        });
      }
      // One row per tool block.
      for (const b of m.blocks || []) {
        if (b.kind !== "tool") continue;
        let toolName = "tool";
        try {
          const payload = JSON.parse(b.payload || "{}");
          const te = toolMap.get(payload.tool_call_id);
          if (te) toolName = te.tool_name || te.name || "tool";
        } catch (_e) {}
        rows.push({
          id: m.id,
          kind: "tool",
          icon: ICONS.tool,
          label: toolName,
          detail: "",
          ts: m.ts || m.created_at,
        });
      }
    }
  }
  return rows;
}

function renderTimeline() {
  const container = $("chat-timeline");
  const messagesEl = $("chat-messages");
  if (!container || !messagesEl) return;
  if (!timelineOpen) {
    container.hidden = true;
    messagesEl.hidden = false;
    return;
  }
  container.hidden = false;
  messagesEl.hidden = true;
  container.textContent = "";

  const sessionId = getActiveId();
  if (!sessionId) return;

  const messages = loadHistory(sessionId);
  // Tool events are fetched separately — they carry tool_name.
  fetch(`/v1/chat/session/${encodeURIComponent(sessionId)}/tool-events`, {
    credentials: "same-origin",
  })
    .then((r) => (r.ok ? r.json() : { data: [] }))
    .then((body) => {
      const rows = buildTimelineRows(messages, body.data || []);
      if (!rows.length) {
        const p = document.createElement("p");
        p.className = "chat-timeline-empty";
        p.textContent = "No events in this session yet.";
        container.appendChild(p);
        return;
      }
      const list = document.createElement("div");
      list.className = "chat-timeline-list";
      for (const row of rows) {
        const rowEl = document.createElement("button");
        rowEl.type = "button";
        rowEl.className = `chat-timeline-row chat-timeline-row--${row.kind}`;
        rowEl.innerHTML = `
          <span class="chat-timeline-icon">${iconSvg(row.icon)}</span>
          <span class="chat-timeline-label">${row.label}</span>
          <span class="chat-timeline-detail">${row.detail}</span>
          <span class="chat-timeline-time">${formatTime(row.ts)}</span>
        `;
        rowEl.addEventListener("click", () => {
          // Switch back to full view and scroll to the message.
          toggleTimeline(false);
          let attempts = 0;
          const tryScroll = () => {
            const el = document.querySelector(`[data-message-id="${row.id}"]`);
            if (el) {
              el.scrollIntoView({ block: "center", behavior: "smooth" });
              el.classList.add("chat-message--highlight");
              setTimeout(() => el.classList.remove("chat-message--highlight"), 2000);
            } else if (attempts < 20) {
              attempts++;
              setTimeout(tryScroll, 100);
            }
          };
          setTimeout(tryScroll, 100);
        });
        list.appendChild(rowEl);
      }
      container.appendChild(list);
    })
    .catch(() => {});
}

function toggleTimeline(force) {
  timelineOpen = typeof force === "boolean" ? force : !timelineOpen;
  const btn = $("chat-timeline-toggle");
  if (btn) btn.setAttribute("aria-pressed", String(timelineOpen));
  renderTimeline();
}

export function initChatTimeline() {
  const btn = $("chat-timeline-toggle");
  if (!btn || btn.__timelineWired) return;
  btn.__timelineWired = true;
  btn.addEventListener("click", () => toggleTimeline());
  // Re-render the timeline when messages change (new message arrives).
  document.addEventListener("nagent:messages-updated", () => {
    if (timelineOpen) renderTimeline();
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatTimeline);
} else {
  initChatTimeline();
}
window.addEventListener("app-shell-mounted", initChatTimeline);
```

Note: verify the event name for "messages updated" — check `chat.js` or
`chat-messages-view.js` for the actual event dispatched when messages change
(e.g. `nagent:messages-updated`, `chat:messages-changed`, etc.). Adjust the
listener accordingly. Also verify `loadHistory` returns messages with `blocks`
attached — if blocks are only on the server response and not in the local
history cache, fetch them from `GET /v1/chat/session/{sid}/messages` instead.

### B.4 Step 4 — Register the script in `index.html`

Find the script registrations at the bottom of `index.html` (around line 2534
where `chat-messages-view.js` is loaded). Add after it:

```html
  <script type="module" src="/static/chat-timeline.js"></script>
```

### B.5 Step 5 — CSS for the timeline

Append to `crates/nagent-server/src/static/style.css` (after line 11094):

```css
.chat-timeline { flex: 1; overflow-y: auto; min-height: 0; padding: 0.5rem; }
.chat-timeline-list { display: flex; flex-direction: column; gap: 2px; }
.chat-timeline-row { display: flex; align-items: center; gap: 0.5rem; width: 100%; padding: 0.3rem 0.5rem; background: transparent; border: none; border-radius: 6px; cursor: pointer; text-align: left; font-family: inherit; font-size: 0.8rem; color: var(--fg); }
.chat-timeline-row:hover { background: var(--bg-elev-2); }
.chat-timeline-icon { flex: none; width: 1.2rem; text-align: center; color: var(--fg-mute); }
.chat-timeline-row--user .chat-timeline-icon { color: var(--accent); }
.chat-timeline-row--tool .chat-timeline-icon { color: var(--warn); }
.chat-timeline-row--approval .chat-timeline-icon { color: var(--ok); }
.chat-timeline-label { flex: none; font-weight: 600; min-width: 5rem; }
.chat-timeline-detail { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--fg-mute); }
.chat-timeline-time { flex: none; font-size: 0.7rem; color: var(--fg-mute); }
.chat-timeline-empty { color: var(--fg-mute); font-size: 0.85rem; padding: 1rem; text-align: center; }
.chat-message--highlight { outline: 2px solid var(--accent); outline-offset: 2px; border-radius: 6px; transition: outline 0.3s ease; }
```

### B.6 Step 6 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_timeline_toggle_and_container() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"chat-timeline-toggle\""),
        "index.html is missing #chat-timeline-toggle button."
    );
    assert!(
        html.contains("id=\"chat-timeline\""),
        "index.html is missing #chat-timeline container."
    );
    assert!(
        html.contains("/static/chat-timeline.js"),
        "index.html does not load /static/chat-timeline.js."
    );
}
```

---

## Part C — S6: Audit log export

### C.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/audit/routes.rs` | 307 | `build_audit_router` (297), `auth_events_handler` (130), `AuditQuery` (25), `AuthEventRow` fields: `id, kind, provider, ip, user_agent, target_service, occurred_at` |
| `crates/nagent-server/src/static/settings-audit.js` | 117 | `AuditSettings` Vue component, `applyTab`, `loadList` |
| `crates/nagent-db/src/events.rs` | 284 | `Events::list_for_user(user_id, limit, kind, since)` |

**Goal**: `GET /api/audit/export?format=csv|json&source=auth-events|webhook-events|runs|approvals&from=&to=`
streams the caller's audit rows as a file download. Whitelisted fields only
(AGENTS.md §6). Frontend: "Export" button in Settings → Audit.

### C.1 Step 1 — Backend: add the export handler

In `crates/nagent-server/src/audit/routes.rs`, add the handler **after**
`approvals_handler` (after line ~280, before `build_audit_router` at line 297):

```rust
/// Query parameters of `GET /api/audit/export` (S6).
#[derive(Debug, Deserialize)]
pub struct AuditExportQuery {
    /// `csv` or `json`. Default `json`.
    #[serde(default = "default_export_format")]
    pub format: String,
    /// `auth-events` | `webhook-events` | `runs` | `approvals`.
    /// Default `auth-events`.
    #[serde(default = "default_export_source")]
    pub source: String,
    /// RFC 3339 lower bound (inclusive). Optional.
    #[serde(default)]
    pub from: Option<String>,
    /// RFC 3339 upper bound (inclusive). Optional.
    #[serde(default)]
    pub to: Option<String>,
}

fn default_export_format() -> String {
    "json".into()
}

fn default_export_source() -> String {
    "auth-events".into()
}

/// Escape a CSV field: wrap in double quotes if it contains a comma,
/// quote, or newline; double any embedded quotes.
fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// `GET /api/audit/export` — download the caller's audit rows as CSV
/// or JSON (S6). Whitelisted fields only: names, statuses, timestamps,
/// provider/kind — never credentials, payloads or signatures
/// (AGENTS.md §6). Per-user scoped; a foreign user's rows are invisible.
pub async fn audit_export_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    Query(q): Query<AuditExportQuery>,
) -> Result<Response, AuthError> {
    let store = audit_store(&state)?;
    let format = q.format.trim().to_lowercase();
    if format != "csv" && format != "json" {
        return Err(AuthError::BadRequest("format must be csv or json".into()));
    }
    let source = q.source.trim();
    // Cap at 10 000 rows per export to bound memory.
    let limit: i64 = 10_000;
    let since = q.from.as_deref().map(str::trim).filter(|s| !s.is_empty());

    match source {
        "auth-events" => {
            let rows = store
                .admin()
                .events
                .list_for_user(user.id, limit, None, since)
                .await
                .map_err(AuthError::from)?;
            if format == "json" {
                let data: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|e| {
                        json!({
                            "kind": e.kind,
                            "provider": e.provider,
                            "target_service": e.target_service,
                            "occurred_at": e.occurred_at.to_rfc3339(),
                        })
                    })
                    .collect();
                Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
            } else {
                let mut csv = String::from("kind,provider,target_service,occurred_at\n");
                for e in &rows {
                    csv.push_str(&format!(
                        "{},{},{},{}\n",
                        csv_field(&e.kind),
                        csv_field(&e.provider),
                        csv_field(e.target_service.as_deref().unwrap_or("")),
                        csv_field(&e.occurred_at.to_rfc3339()),
                    ));
                }
                Ok((
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "text/csv; charset=utf-8",
                    )],
                    csv,
                )
                    .into_response())
            }
        }
        "webhook-events" => {
            let rows = store
                .admin()
                .webhook_events
                .list_for_user(user.id, limit, None)
                .await
                .map_err(AuthError::from)?;
            if format == "json" {
                let data: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|e| {
                        json!({
                            "source": e.source,
                            "event": e.event,
                            "repo": e.repo,
                            "status": e.status,
                            "received_at": e.received_at.to_rfc3339(),
                        })
                    })
                    .collect();
                Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
            } else {
                let mut csv = String::from("source,event,repo,status,received_at\n");
                for e in &rows {
                    csv.push_str(&format!(
                        "{},{},{},{},{}\n",
                        csv_field(&e.source),
                        csv_field(&e.event),
                        csv_field(e.repo.as_deref().unwrap_or("")),
                        csv_field(&e.status),
                        csv_field(&e.received_at.to_rfc3339()),
                    ));
                }
                Ok((
                    [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                    csv,
                )
                    .into_response())
            }
        }
        "runs" => {
            let rows = store
                .for_user(user.id)
                .blueprints()
                .list_recent_runs_filtered(limit, None)
                .await
                .map_err(AuthError::from)?;
            if format == "json" {
                let data: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "blueprint": r.blueprint,
                            "task": r.task,
                            "source": r.source,
                            "status": r.status,
                            "started_at": r.started_at.to_rfc3339(),
                            "finished_at": r.finished_at.map(|t| t.to_rfc3339()),
                        })
                    })
                    .collect();
                Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
            } else {
                let mut csv = String::from("blueprint,task,source,status,started_at,finished_at\n");
                for r in &rows {
                    csv.push_str(&format!(
                        "{},{},{},{},{},{}\n",
                        csv_field(&r.blueprint),
                        csv_field(r.task.as_deref().unwrap_or("")),
                        csv_field(r.source.as_deref().unwrap_or("")),
                        csv_field(&r.status),
                        csv_field(&r.started_at.to_rfc3339()),
                        csv_field(
                            &r.finished_at
                                .map(|t| t.to_rfc3339())
                                .unwrap_or_default()
                        ),
                    ));
                }
                Ok((
                    [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                    csv,
                )
                    .into_response())
            }
        }
        "approvals" => {
            let rows = store
                .for_user(user.id)
                .pending_approvals()
                .list(None, limit)
                .await
                .map_err(AuthError::from)?;
            if format == "json" {
                let data: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|r| {
                        json!({
                            "tool_name": r.tool_name,
                            "status": r.status,
                            "decided_by": r.decided_by,
                            "created_at": r.created_at.to_rfc3339(),
                        })
                    })
                    .collect();
                Ok(Json(json!({ "data": data, "count": data.len() })).into_response())
            } else {
                let mut csv = String::from("tool_name,status,decided_by,created_at\n");
                for r in &rows {
                    csv.push_str(&format!(
                        "{},{},{},{}\n",
                        csv_field(&r.tool_name),
                        csv_field(&r.status),
                        csv_field(r.decided_by.as_deref().unwrap_or("")),
                        csv_field(&r.created_at.to_rfc3339()),
                    ));
                }
                Ok((
                    [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                    csv,
                )
                    .into_response())
            }
        }
        other => Err(AuthError::BadRequest(format!(
            "unknown source `{other}` — expected auth-events|webhook-events|runs|approvals"
        ))),
    }
}
```

Note: verify the exact field names on the row types (`WebhookEventRow`,
`BlueprintRunRow`, `PendingApprovalRow`) by checking `crates/nagent-db/src/types.rs`
and the respective repository files. Adjust field accessors if they differ
(e.g. `r.task` may be `Option<String>` or a plain `String`).

### C.2 Step 2 — Register the export route

In `crates/nagent-server/src/audit/routes.rs`, in `build_audit_router` (line 297),
add the export route:

Find:
```rust
        .route("/api/audit/approvals", get(approvals_handler))
```

Replace with:
```rust
        .route("/api/audit/approvals", get(approvals_handler))
        .route("/api/audit/export", get(audit_export_handler))
```

### C.3 Step 3 — Frontend: add Export button in `settings-audit.js`

In `crates/nagent-server/src/static/settings-audit.js`, inside `setup()`,
add an export function. Insert **after** `applyTab` (after line ~73):

```javascript
    async function exportAudit() {
      const source = activeTab.value === "overview" ? "auth-events" : activeTab.value;
      const format = "csv";
      const url = `/api/audit/export?format=${format}&source=${encodeURIComponent(source)}`;
      try {
        const resp = await fetch(url, { credentials: "same-origin" });
        if (!resp.ok) {
          banner.value = `Export failed: HTTP ${resp.status}`;
          return;
        }
        const blob = await resp.blob();
        const a = document.createElement("a");
        a.href = URL.createObjectURL(blob);
        a.download = `audit-${source}-${new Date().toISOString().slice(0, 10)}.${format}`;
        a.click();
        URL.revokeObjectURL(a.href);
        banner.value = "";
      } catch (e) {
        banner.value = `Export failed: ${e.message}`;
      }
    }
```

Add `exportAudit` to the return object of `setup()`.

### C.4 Step 4 — Frontend: add Export button in `index.html`

Find the Settings → Audit section in `index.html`. Search for `settings-audit`
to find the mount point. Add an Export button near the audit tab navigation.
The exact location depends on the audit settings HTML structure — look for
the element with id `settings-audit` and add the button inside its header area:

```html
<button id="audit-export-btn" type="button" class="ghost"
        @click="exportAudit"
        title="Download the current audit tab as CSV">Export CSV</button>
```

Note: since `settings-audit.js` uses `mountApp("#settings-audit", AuditSettings)`,
the button must be inside the `#settings-audit` element and use Vue's `@click`
binding. Verify the existing HTML structure of `#settings-audit` first.

### C.5 Step 5 — Tests

Add to `crates/nagent-server/tests/audit_e2e.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_csv_auth_events() {
    // Boot harness — copy pattern from existing tests in this file.
    // 1. Record a few auth events for the user.
    // 2. GET /api/audit/export?format=csv&source=auth-events
    // 3. Assert: 200, Content-Type is text/csv, body starts with
    //    "kind,provider,target_service,occurred_at\n".
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_json_auth_events() {
    // GET /api/audit/export?format=json&source=auth-events
    // Assert: 200, JSON body with data array, no credential fields.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_rejects_bad_format() {
    // GET /api/audit/export?format=xml → 400.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_rejects_bad_source() {
    // GET /api/audit/export?source=nonexistent → 400.
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_is_user_scoped() {
    // User A has events. User B exports → empty result (not an error).
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_export_csv_escapes_commas_and_quotes() {
    // Record an event with kind containing a comma and a double-quote.
    // Export as CSV → assert proper RFC 4180 escaping (wrap in quotes,
    // double embedded quotes).
}
```

---

## Part D — U6: Smart composer suggestions (frontend-only)

### D.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/index.html` | 2670 | `#chat-form` (727), `#chat-input` textarea (728) |
| `crates/nagent-server/src/static/chat-composer-view.js` | 351 | `ComposerView` Vue component, `text` ref, slash/mention menus |
| `crates/nagent-server/src/static/chat-sessions.js` | 134 | `getActiveId`, `loadHistory` |

**Goal**: contextual suggestion chips above the composer input, derived from:
- Attached sandbox (recently modified files via `GET /api/sandboxes/{id}/repos/{dest}/status`)
- Configured integrations (GitHub → "Check pending PRs", email → "Summarize inbox")
- Previous session topic (last user message of the previous session)

Chips are dismissible per-session (stored in `sessionStorage`), non-intrusive
(ghost-styled, small, above the textarea).

### D.1 Step 1 — Add the suggestions container in `index.html`

Find `#chat-form` (line 727). Insert a suggestions container **before** the
textarea (line 728):

Find:
```html
    <form id="chat-form">
      <textarea id="chat-input" rows="1"
```

Replace with:
```html
    <form id="chat-form">
      <div id="chat-suggestions" class="chat-suggestions" hidden></div>
      <textarea id="chat-input" rows="1"
```

### D.2 Step 2 — Create `static/chat-suggestions.js`

Create `crates/nagent-server/src/static/chat-suggestions.js`:

```javascript
import { getActiveId, loadHistory, loadSessions, sortedSessions } from "/static/chat-sessions.js";

const $ = (id) => document.getElementById(id);
const DISMISS_KEY = "nagent.chat.suggestions.dismissed";

function getDismissed() {
  try {
    return JSON.parse(sessionStorage.getItem(DISMISS_KEY) || "[]");
  } catch (_e) {
    return [];
  }
}

function dismissSuggestion(id) {
  const d = getDismissed();
  if (!d.includes(id)) d.push(id);
  try {
    sessionStorage.setItem(DISMISS_KEY, JSON.stringify(d));
  } catch (_e) {}
}

function buildSuggestions() {
  const suggestions = [];
  const dismissed = getDismissed();
  const sessionId = getActiveId();

  // 1. Previous session topic: last user message of the previous session.
  const sessions = sortedSessions(loadSessions()).filter((s) => s.id !== sessionId);
  if (sessions.length > 0) {
    const prev = sessions[0];
    const history = loadHistory(prev.id);
    const lastUser = [...history].reverse().find((m) => m.role === "user");
    if (lastUser && lastUser.content) {
      const topic = lastUser.content.slice(0, 60);
      const id = `prev-topic:${prev.id}`;
      if (!dismissed.includes(id)) {
        suggestions.push({
          id,
          label: `Continue: ${topic}${topic.length >= 60 ? "…" : ""}`,
          action: () => {
            document.dispatchEvent(
              new CustomEvent("nagent:session-switch", { detail: { id: prev.id } }),
            );
          },
        });
      }
    }
  }

  // 2. Integration-based suggestions (static, feature-detected).
  const integrationSuggestions = [
    {
      id: "github-prs",
      label: "Check pending PRs",
      prompt: "List my open pull requests and summarize their CI status.",
      feature: "github",
    },
    {
      id: "email-inbox",
      label: "Summarize inbox",
      prompt: "Summarize my latest inbox messages.",
      feature: "email",
    },
  ];
  // Feature detection: check /api/features for enabled integrations.
  fetch("/api/features", { credentials: "same-origin" })
    .then((r) => (r.ok ? r.json() : {}))
    .then((features) => {
      for (const s of integrationSuggestions) {
        if (dismissed.includes(s.id)) continue;
        // Simple heuristic: show GitHub suggestion when the PRs tab exists.
        if (s.id === "github-prs" && !document.getElementById("mode-prs-btn")) continue;
        if (s.id === "email-inbox" && !features.email) continue;
        addChip(s.id, s.label, () => {
          const input = $("chat-input");
          if (input) {
            input.value = s.prompt;
            input.dispatchEvent(new Event("input", { bubbles: true }));
            input.focus();
          }
        });
      }
    })
    .catch(() => {});

  return suggestions;
}

function addChip(id, label, onClick) {
  const container = $("chat-suggestions");
  if (!container) return;
  const chip = document.createElement("span");
  chip.className = "chat-suggestion-chip";
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-suggestion-chip-label";
  btn.textContent = label;
  btn.addEventListener("click", onClick);
  const close = document.createElement("button");
  close.type = "button";
  close.className = "chat-suggestion-chip-close";
  close.setAttribute("aria-label", "Dismiss suggestion");
  close.textContent = "×";
  close.addEventListener("click", () => {
    dismissSuggestion(id);
    chip.remove();
    if (!container.children.length) container.hidden = true;
  });
  chip.append(btn, close);
  container.appendChild(chip);
  container.hidden = false;
}

function renderSuggestions() {
  const container = $("chat-suggestions");
  if (!container) return;
  container.textContent = "";
  container.hidden = true;
  for (const s of buildSuggestions()) {
    addChip(s.id, s.label, s.action);
  }
}

export function initChatSuggestions() {
  renderSuggestions();
  // Re-render when the session changes.
  document.addEventListener("nagent:session-switch", () => {
    setTimeout(renderSuggestions, 300);
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatSuggestions);
} else {
  initChatSuggestions();
}
window.addEventListener("app-shell-mounted", initChatSuggestions);
```

Note: the `/api/features` response shape and the `features.email` flag name
should be verified against the actual `/api/features` handler. Adjust the
feature-detection logic to match what's actually returned.

### D.3 Step 3 — Register the script in `index.html`

Find the script registrations at the bottom of `index.html` (around line 2512
where `chat-composer-view.js` is loaded). Add after it:

```html
  <script type="module" src="/static/chat-suggestions.js"></script>
```

### D.4 Step 4 — CSS for suggestion chips

Append to `crates/nagent-server/src/static/style.css` (after line 11094):

```css
.chat-suggestions { display: flex; flex-wrap: wrap; gap: 0.3rem; padding: 0.3rem 0.5rem; }
.chat-suggestion-chip { display: inline-flex; align-items: center; gap: 0.2rem; background: var(--bg-elev-2); border: 1px solid var(--border); border-radius: 12px; padding: 0.15rem 0.5rem; font-size: 0.75rem; }
.chat-suggestion-chip-label { background: transparent; border: none; color: var(--fg-mute); cursor: pointer; font-family: inherit; font-size: inherit; padding: 0; }
.chat-suggestion-chip-label:hover { color: var(--fg); }
.chat-suggestion-chip-close { background: transparent; border: none; color: var(--fg-mute); cursor: pointer; font-size: 0.9rem; line-height: 1; padding: 0 0.1rem; }
.chat-suggestion-chip-close:hover { color: var(--error); }
```

### D.5 Step 5 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_suggestions_container_and_script() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("id=\"chat-suggestions\""),
        "index.html is missing #chat-suggestions container."
    );
    assert!(
        html.contains("/static/chat-suggestions.js"),
        "index.html does not load /static/chat-suggestions.js."
    );
}
```

---

## Part E — Documentation sync (AGENTS.md §5, same commit)

### E.1 `docs/architecture.md`

- In the `mount_chat_sessions` bullet (§1.1), add:
  `` `GET /v1/chat/search/messages?q=` (S4: cross-session message content
  search, LIKE-based, user-scoped, capped at 50) ``.
- In the audit center row (§1.3 table), add:
  `` `GET /api/audit/export?format=csv|json&source=…` (S6: CSV/JSON export
  of the caller's audit rows, whitelisted fields only) ``.

### E.2 `docs/ui_features.md`

- In the Discussion mode section (§4), add bullets for:
  - Timeline view toggle in the chat header (condensed event list, click-to-scroll).
  - Smart composer suggestion chips above the input (dismissible per-session).
  - Sidebar search now also matches message content across sessions (S4).
- In the Settings → Audit section, add: "Export CSV button downloads the
  current audit tab."

---

## Effort summary

| Part | Feature | Backend | Frontend | Effort | Depends on |
| --- | --- | --- | --- | --- | --- |
| A | S4 cross-session search | `chat_messages.rs` + `messages.rs` + route | `app-sidebar.js` + `index.html` + CSS | S–M | Nothing |
| B | U4 session timeline | None | `chat-timeline.js` (new) + `index.html` + CSS | M | Nothing |
| C | S6 audit export | `audit/routes.rs` | `settings-audit.js` + `index.html` | S | Nothing |
| D | U6 smart composer | None | `chat-suggestions.js` (new) + `index.html` + CSS | S | Nothing |
| E | Doc sync | — | — | XS | A+B+C+D |

All four parts are fully independent and can land in separate commits.
