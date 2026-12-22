# Plan — N13 quick actions + N3 tool retry + N2 CI log tail + N6 diff keyboard nav + N7 notification center + N9 global search

> Status: proposed 2026-12-22. Plan ID `1798000000002-ux-comfort-bundle`.
> Self-contained: execute top-to-bottom. Every path, line number, code snippet is exact.
> Target: implementable by a mid-tier LLM with careful reading. Six independent features.
> Parts A–D are frontend-only. Part E (N7) needs a small backend addition. Part F (N9) is frontend-only.
> They can land in separate commits.
>
> Reference: consolidated plan `1797281405596` §2.3 (N2, N6) and §3.1 (N3, N7, N9, N13).

---

## Part A — N13: Quick actions on tool cards (frontend-only, S)

### A.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/chat/tools.js` | 1113 | `resolveToolBubble` (569), `toolEntryState` (560), tool card host creation (~497) |
| `crates/nagent-server/src/static/chat/tool-cards.js` | 198 | `buildEditCard` (45), `buildExecCard` (122), `parseToolRich` (8) |
| `crates/nagent-db/src/chat_tool_events.rs` | 352 | `ToolEventRecord{id, tool_call_id, name, ok, content_full, content_llm, duration_ms, decision, ts}` (23) |

Tool result cards are rendered as `.chat-tool-card-host[data-tool-id]` elements inside
assistant message bubbles. Each host has `dataset.toolId` and `dataset.toolName`.
The card content is built by `mountToolCard` (from `tool-cards.js` or the default renderer).

**Goal**: add a row of small action buttons at the bottom of each tool result card,
contextual to the tool name and result state:
- `local_exec` with error → "Copy error" button
- `github_*` → "Open in GitHub" link button
- `query_metrics` → "Copy PromQL" button
- Any tool with `ok: false` → "Copy error" button

### A.1 Step 1 — Add the quick-actions renderer in `tools.js`

In `crates/nagent-server/src/static/chat/tools.js`, find the `resolveToolBubble` function
(line 569). After the `view.update({...})` call inside the `for (const entry of entries)`
loop (around line 595), add a call to render quick actions. First, add the helper
function **before** `resolveToolBubble` (after line 568):

```javascript
function renderQuickActions(entry, name, ok, content) {
  // Remove any existing quick-actions row to avoid duplicates on re-render.
  const existing = entry.querySelector(".chat-tool-quick-actions");
  if (existing) existing.remove();

  const actions = [];

  // Copy error — any failed tool.
  if (!ok && content) {
    actions.push({
      label: "Copy error",
      onClick: () => {
        navigator.clipboard?.writeText(String(content)).catch(() => {});
      },
    });
  }

  // GitHub tools → open in GitHub.
  if (name.startsWith("github_")) {
    actions.push({
      label: "Open in GitHub",
      onClick: () => {
        // Best-effort: extract owner/repo from args if available.
        const args = entry._args ?? {};
        const owner = args.owner || "";
        const repo = args.repo || "";
        if (owner && repo) {
          window.open(`https://github.com/${owner}/${repo}`, "_blank", "noopener");
        } else {
          window.open("https://github.com", "_blank", "noopener");
        }
      },
    });
  }

  // query_metrics → copy the PromQL query from args.
  if (name === "query_metrics") {
    actions.push({
      label: "Copy PromQL",
      onClick: () => {
        const args = entry._args ?? {};
        const query = args.query || args.promql || "";
        if (query) navigator.clipboard?.writeText(String(query)).catch(() => {});
      },
    });
  }

  // local_exec → copy the full command.
  if (name === "local_exec") {
    actions.push({
      label: "Copy command",
      onClick: () => {
        const args = entry._args ?? {};
        const argv = Array.isArray(args.argv) ? args.argv.join(" ") : "";
        if (argv) navigator.clipboard?.writeText(argv).catch(() => {});
      },
    });
  }

  if (!actions.length) return;

  const row = document.createElement("div");
  row.className = "chat-tool-quick-actions";
  for (const a of actions) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "ghost chat-tool-quick-action";
    btn.textContent = a.label;
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      a.onClick();
    });
    row.appendChild(btn);
  }
  entry.appendChild(row);
}
```

Then, inside `resolveToolBubble`, in the `for (const entry of entries)` loop,
after the `view.update({...})` block (around line 595-610), add:

```javascript
    renderQuickActions(entry, name, ok, content);
```

Find the exact location by searching for `view.update({` inside `resolveToolBubble`
and adding the call after the closing `});` of that block.

### A.2 Step 2 — CSS for quick actions

Append to `crates/nagent-server/src/static/style.css` (after the last line):

```css
.chat-tool-quick-actions { display: flex; flex-wrap: wrap; gap: 0.3rem; padding: 0.3rem 0.5rem; border-top: 1px solid var(--border); margin-top: 0.3rem; }
.chat-tool-quick-action { font-size: 0.7rem; padding: 0.15rem 0.4rem; }
```

### A.3 Step 3 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_js_has_quick_actions() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("renderQuickActions"),
        "tools.js is missing renderQuickActions — N13 quick actions not implemented."
    );
    assert!(
        js.contains("chat-tool-quick-actions"),
        "tools.js is missing the quick-actions CSS class."
    );
    let css = reqwest::get(format!("{base}/static/style.css"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        css.contains("chat-tool-quick-actions"),
        "style.css is missing .chat-tool-quick-actions rules."
    );
}
```

---

## Part B — N3: Tool call retry with modified args (frontend-only, S–M)

### B.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/chat/tools.js` | 1113 | `resolveToolBubble` (569), entry `_args` stored at creation (~518) |
| `crates/nagent-server/src/static/chat.js` | 805 | `sendTyped` / `sendNew` for sending messages |
| `crates/nagent-db/src/chat_tool_events.rs` | 352 | `ToolEventRecord` has `content_full` but NOT the original args |

The original tool args are stored client-side on the entry element as `entry._args`
(set at card creation time, line ~518). They are NOT persisted server-side in
`chat_tool_events` — only the result content is.

**Goal**: on each errored tool card, a "Retry" button that opens a small inline
form prefilled with the original args (as editable JSON), and on submit, sends
a chat message asking the LLM to re-call the tool with the modified args.

**Simplification for mid-tier LLM**: instead of a complex inline form, the Retry
button copies a prefilled prompt into the chat composer. The user edits the args
in the composer and sends. This avoids building a whole form UI and reuses the
existing composer.

### B.1 Step 1 — Add the retry button in `tools.js`

In `crates/nagent-server/src/static/chat/tools.js`, inside the `renderQuickActions`
function added in Part A, add a "Retry" action for errored tools. Find the
`if (!ok && content)` block and extend it:

Find:
```javascript
  // Copy error — any failed tool.
  if (!ok && content) {
    actions.push({
      label: "Copy error",
      onClick: () => {
        navigator.clipboard?.writeText(String(content)).catch(() => {});
      },
    });
  }
```

Replace with:
```javascript
  // Copy error + Retry — any failed tool.
  if (!ok && content) {
    actions.push({
      label: "Copy error",
      onClick: () => {
        navigator.clipboard?.writeText(String(content)).catch(() => {});
      },
    });
    actions.push({
      label: "Retry",
      onClick: () => {
        const args = entry._args ?? {};
        const argsJson = JSON.stringify(args, null, 2);
        const prompt = `The tool call \`${name}\` failed with error:\n\`\`\`\n${String(content).slice(0, 500)}\n\`\`\`\n\nPlease retry \`${name}\` with these args (edit if needed):\n\`\`\`json\n${argsJson}\n\`\`\``;
        const input = document.getElementById("chat-input");
        if (input) {
          input.value = prompt;
          input.dispatchEvent(new Event("input", { bubbles: true }));
          input.focus();
          // Switch to discussion mode if not already there.
          document.getElementById("mode-discussion-btn")?.click();
        }
      },
    });
  }
```

### B.2 Step 2 — Tests

Add to `crates/nagent-server/tests/static_assets.rs` (extend the N13 test):

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_js_has_retry_action() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/chat/tools.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("\"Retry\"") || js.contains("'Retry'"),
        "tools.js is missing the Retry quick action — N3 not implemented."
    );
}
```

---

## Part C — N2: CI log tail in run view (frontend-only, S)

### C.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/blueprint-run-view.js` | 204 | `ci` reactive (13), `ciResult` (103), `RunDrawer` template |
| `crates/nagent-server/src/static/blueprint-run.js` | 572 | `checkRunCi` (496), fetches `…/runs/{id}/ci` |
| `crates/nagent-server/src/static/index.html` | 2704 | `#bp-run-ci` section (1355), CI jobs list (1367) |
| `crates/nagent-server/src/sandboxes/ci.rs` | 202 | `ci_for_repo_dir` (69) — already includes `log_excerpt` for failed jobs! |

**Key discovery**: the CI summary endpoint `GET …/runs/{id}/ci` **already returns**
`log_excerpt` for failed jobs (see `ci.rs` line ~176-184). The frontend just
doesn't render it yet. The `ci.jobs` array items have `{name, conclusion, url, log_excerpt}`.

**Goal**: render the `log_excerpt` in the CI section of the run drawer, inside
a collapsible `<details>` per failed job.

### C.1 Step 1 — Update the CI template in `index.html`

In `crates/nagent-server/src/static/index.html`, find the CI jobs list (line 1367):

```html
              <ul v-if="ci.jobs.length" class="bp-run-ci-jobs">
                <li v-for="(j, ji) in ci.jobs" :key="ji"><code>{{ j.name }}</code> — {{ j.conclusion }}</li>
              </ul>
```

Replace with:
```html
              <ul v-if="ci.jobs.length" class="bp-run-ci-jobs">
                <li v-for="(j, ji) in ci.jobs" :key="ji">
                  <code>{{ j.name }}</code> — {{ j.conclusion }}
                  <a v-if="j.url" :href="j.url" target="_blank" rel="noopener">↗</a>
                  <details v-if="j.log_excerpt" class="bp-run-ci-log">
                    <summary>Log tail</summary>
                    <pre class="bp-run-ci-log-body">{{ j.log_excerpt }}</pre>
                  </details>
                </li>
              </ul>
```

### C.2 Step 2 — CSS for CI log tail

Append to `crates/nagent-server/src/static/style.css`:

```css
.bp-run-ci-log { margin-top: 0.3rem; }
.bp-run-ci-log summary { cursor: pointer; color: var(--accent); font-size: 0.75rem; }
.bp-run-ci-log-body { margin: 0.3rem 0 0; padding: 0.5rem; background: var(--code-bg); border: 1px solid var(--border); border-radius: 4px; font-family: var(--font-mono); font-size: 0.7rem; line-height: 1.4; max-height: 300px; overflow-y: auto; white-space: pre-wrap; word-break: break-all; }
```

### C.3 Step 3 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_ci_log_tail() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        html.contains("bp-run-ci-log"),
        "index.html is missing the CI log tail details element — N2 not implemented."
    );
    assert!(
        html.contains("j.log_excerpt"),
        "index.html CI template does not render j.log_excerpt."
    );
}
```

---

## Part D — N6: Diff review keyboard navigation (frontend-only, S)

### D.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/sandboxes-view.js` | 1769 | `makeDrawer` (895), `openDiffDrawer` (961), `renderDiffBody` (652), `closeActiveDrawer` (886) |
| `crates/nagent-server/src/static/drawer.js` | — | `openDrawerRoot`, `closeDrawerRoot` |

The diff drawer is created by `makeDrawer` which registers an `Escape` keydown
handler on `document` (capture phase). File sections are `.sandbox-diff-file`
elements with `data-collapsed` attribute. The drawer header is `.sandbox-diff-header`.

**Goal**: when the diff drawer is open, keyboard shortcuts work:
- `j` / `k` — expand+scroll to next/previous file
- `a` — toggle all files expanded/collapsed
- Shortcut hint shown in the drawer header

### D.1 Step 1 — Add keyboard navigation in `sandboxes-view.js`

In `crates/nagent-server/src/static/sandboxes-view.js`, find the `makeDrawer`
function (line 895). Inside it, after the existing `onKeydown` handler is defined
(around line 940), extend it to handle diff navigation keys. Find:

```javascript
  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeActiveDrawer();
    }
  };
```

Replace with:
```javascript
  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeActiveDrawer();
      return;
    }
    // N6: diff review keyboard navigation — only when the drawer
    // contains a diff body (`.sandbox-diff-file` elements present).
    const diffFiles = overlay.querySelectorAll(".sandbox-diff-file");
    if (!diffFiles.length) return;
    if (e.target.tagName === "INPUT" || e.target.tagName === "TEXTAREA") return;

    if (e.key === "j" || e.key === "k") {
      e.preventDefault();
      const files = Array.from(diffFiles);
      const current = files.findIndex((f) => {
        const r = f.getBoundingClientRect();
        return r.top >= 0 && r.top < window.innerHeight / 2;
      });
      const next = e.key === "j"
        ? Math.min(current + 1, files.length - 1)
        : Math.max(current - 1, 0);
      const target = files[next];
      if (target) {
        target.dataset.collapsed = "false";
        target.scrollIntoView({ block: "start", behavior: "smooth" });
      }
    }

    if (e.key === "a") {
      e.preventDefault();
      const anyCollapsed = Array.from(diffFiles).some(
        (f) => f.dataset.collapsed === "true",
      );
      for (const f of diffFiles) {
        f.dataset.collapsed = anyCollapsed ? "false" : "true";
      }
    }
  };
```

### D.2 Step 2 — Add shortcut hint in the diff drawer header

In `renderDiffBody` (line 652), find the header creation (around line 654-675).
After the `header.appendChild(stats);` line, add a keyboard hint span:

Find:
```javascript
  header.appendChild(stats);
```

Insert **after** it:
```javascript
  const hint = document.createElement("span");
  hint.className = "sandbox-diff-kbd-hint";
  hint.textContent = "j/k: navigate · a: toggle all";
  header.appendChild(hint);
```

### D.3 Step 3 — CSS

Append to `crates/nagent-server/src/static/style.css`:

```css
.sandbox-diff-kbd-hint { font-size: 0.7rem; color: var(--fg-mute); white-space: nowrap; }
```

### D.4 Step 4 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sandboxes_view_has_diff_keyboard_nav() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/sandboxes-view.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("sandbox-diff-kbd-hint"),
        "sandboxes-view.js is missing the keyboard hint — N6 not implemented."
    );
    assert!(
        js.contains("e.key === \"j\"") || js.contains("e.key === 'j'"),
        "sandboxes-view.js is missing j/k keyboard navigation."
    );
}
```

---

## Part E — N7: Unified notification center (backend + frontend, M)

### E.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/reminders/hub.rs` | 249 | `EventHub`, `ServerEvent` enum (46): `ReminderDue`, `TimerDue`, `ScheduleReport`, `SpecStage` |
| `crates/nagent-server/src/static/chat/activity.js` | 224 | WS client for `/api/events`, `handleEvent` (127) |
| `crates/nagent-server/src/static/index.html` | 2704 | `.sidebar-head` (56), `.chat-header` (433) |
| `crates/nagent-db/src/` | — | No `notifications` table yet |

**Goal**: a bell icon in the sidebar header with unread count. Click opens a panel
listing notifications. Notifications are persisted in a new `notifications` table
and pushed live via the existing `EventHub`.

**Simplification**: v1 persists only `reminder_due` and `schedule_report` events
(the two that already fire through `EventHub`). CI failures and webhook events
are NOT persisted in v1 — they can be added later. This keeps the migration
small and the plan implementable.

### E.1 Step 1 — DB migration: `notifications` table

Create a new migration file. Check the latest migration number in
`crates/nagent-db/migrations/` (both `sqlite/` and `postgres/` subdirs exist).
Create the next number (e.g. `0044_notifications.sql` for sqlite and the PG equivalent):

**SQLite** (`crates/nagent-db/migrations/sqlite/0044_notifications.sql`):
```sql
CREATE TABLE IF NOT EXISTS notifications (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    read INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    source_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_notifications_user_unread
    ON notifications(user_id, read, created_at DESC);
```

**Postgres** (`crates/nagent-db/migrations/postgres/0044_notifications.sql`):
```sql
CREATE TABLE IF NOT EXISTS notifications (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    read BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL,
    source_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_notifications_user_unread
    ON notifications(user_id, read, created_at DESC);
```

Note: check the exact migration naming convention and numbering by listing
`crates/nagent-db/migrations/sqlite/` and `crates/nagent-db/migrations/postgres/`.
Adjust the file number accordingly.

### E.2 Step 2 — DB repository: `notifications.rs`

Create `crates/nagent-db/src/notifications.rs` following the same pattern as
`reminders.rs`. The repository needs:
- `NotificationRecord { id, user_id, kind, title, body, read, created_at, source_id }`
- `NewNotification { kind, title, body, source_id }`
- `Notifications::for_user(user_id) -> ScopedNotifications`
- `ScopedNotifications::list(limit) -> Vec<NotificationRecord>` (unread first, newest first)
- `ScopedNotifications::unread_count() -> i64`
- `ScopedNotifications::insert(NewNotification) -> NotificationRecord`
- `ScopedNotifications::mark_read(id) -> bool`
- `ScopedNotifications::mark_all_read() -> u64`

Follow the exact dual-backend pattern from `crates/nagent-db/src/reminders.rs`
(Sqlite + Postgres sub-modules, `AnyPool` dispatch, `for_user` scoping).
Register the module in `crates/nagent-db/src/lib.rs`.

### E.3 Step 3 — Backend: persist notifications on EventHub broadcast

In `crates/nagent-server/src/reminders/supervisor.rs`, find where `ReminderDue`
events are broadcast (search for `hub.broadcast` or `ServerEvent::ReminderDue`).
After the broadcast call, also insert a notification row:

```rust
// After the existing hub.broadcast(...) call for ReminderDue:
if let Some(notif_store) = state.notifications.as_ref() {
    let _ = notif_store
        .for_user(user_id)
        .insert(NewNotification {
            kind: "reminder".into(),
            title: "Reminder".into(),
            body: message.clone(),
            source_id: Some(reminder_id.to_string()),
        })
        .await;
}
```

Do the same for `ScheduleReport` in `crates/nagent-server/src/blueprints/routes.rs`
(where `deliver_chat_report` broadcasts `ScheduleReport`).

Wire the `Notifications` store into `AppState` (in `crates/nagent-server/src/state.rs`)
following the same pattern as other stores.

### E.4 Step 4 — Backend: HTTP routes for notifications

Create `crates/nagent-server/src/notifications/routes.rs`:

```rust
//! Notification center HTTP surface (N7).

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension as AxumExtension, Json, Router};
use serde_json::json;
use std::sync::Arc;

use crate::AppState;
use crate::auth::error::AuthError;
use crate::auth::session::AuthUser;

pub async fn list_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = state.notifications.as_ref()
        .ok_or_else(|| AuthError::Internal("notifications not wired".into()))?;
    let rows = store.for_user(user.id).list(100).await.map_err(AuthError::from)?;
    let unread = store.for_user(user.id).unread_count().await.map_err(AuthError::from)?;
    let data: Vec<serde_json::Value> = rows.iter().map(|n| json!({
        "id": n.id.to_string(),
        "kind": n.kind,
        "title": n.title,
        "body": n.body,
        "read": n.read,
        "created_at": n.created_at.to_rfc3339(),
    })).collect();
    Ok(Json(json!({ "data": data, "unread": unread })).into_response())
}

pub async fn mark_read_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<Response, AuthError> {
    let store = state.notifications.as_ref()
        .ok_or_else(|| AuthError::Internal("notifications not wired".into()))?;
    let nid = uuid::Uuid::parse_str(&id)
        .map_err(|_| AuthError::BadRequest("bad notification id".into()))?;
    let ok = store.for_user(user.id).mark_read(nid).await.map_err(AuthError::from)?;
    Ok(Json(json!({ "ok": ok })).into_response())
}

pub async fn mark_all_read_handler(
    State(state): State<Arc<AppState>>,
    AxumExtension(user): AxumExtension<AuthUser>,
) -> Result<Response, AuthError> {
    let store = state.notifications.as_ref()
        .ok_or_else(|| AuthError::Internal("notifications not wired".into()))?;
    let count = store.for_user(user.id).mark_all_read().await.map_err(AuthError::from)?;
    Ok(Json(json!({ "ok": true, "count": count })).into_response())
}

pub fn build_notifications_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/notifications", get(list_handler))
        .route("/api/notifications/{id}/read", post(mark_read_handler))
        .route("/api/notifications/read-all", post(mark_all_read_handler))
}
```

Register the router in `crates/nagent-server/src/http/mod.rs` (in `build_router`,
next to where `mount_reminders` or similar is called).

### E.5 Step 5 — Frontend: bell icon + panel

In `crates/nagent-server/src/static/index.html`, find `.sidebar-head` (line 56).
Add a bell button **after** the `<h1>nagent</h1>` line:

```html
      <h1>nagent</h1>
      <button id="notifications-bell" type="button" class="chat-icon-btn"
              aria-label="Notifications" title="Notifications"
              aria-expanded="false" aria-controls="notifications-panel"
              hidden>
        <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true" focusable="false">
          <path fill="currentColor" d="M12 22a2 2 0 0 0 2-2h-4a2 2 0 0 0 2 2zm6-6v-5c0-3.07-1.63-5.64-4.5-6.32V4a1.5 1.5 0 0 0-3 0v.68C7.64 5.36 6 7.92 6 11v5l-2 2v1h16v-1l-2-2z"/>
        </svg>
        <span id="notifications-badge" class="chat-todo-btn-badge" hidden></span>
      </button>
```

Then add the panel **after** the `</aside>` that closes `#app-sidebar`:

```html
    <div id="notifications-panel" class="notifications-panel" hidden>
      <header class="notifications-panel-head">
        <h3>Notifications</h3>
        <button id="notifications-mark-all" type="button" class="ghost">Mark all read</button>
        <button id="notifications-close" type="button" class="ghost">×</button>
      </header>
      <ul id="notifications-list" class="notifications-list"></ul>
    </div>
```

### E.6 Step 6 — Frontend: `notifications.js`

Create `crates/nagent-server/src/static/notifications.js`:

```javascript
const $ = (id) => document.getElementById(id);

let panelOpen = false;

async function apiFetch(path, method = "GET", body = null) {
  const opts = { method, credentials: "same-origin", headers: { Accept: "application/json" } };
  if (body) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const resp = await fetch(path, opts);
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return resp.json();
}

async function refreshBadge() {
  try {
    const body = await apiFetch("/api/notifications");
    const badge = $("notifications-badge");
    const bell = $("notifications-bell");
    if (badge && bell) {
      if (body.unread > 0) {
        badge.textContent = String(body.unread);
        badge.hidden = false;
        bell.hidden = false;
      } else {
        badge.hidden = true;
        bell.hidden = false;
      }
    }
  } catch (_e) {
    const bell = $("notifications-bell");
    if (bell) bell.hidden = true;
  }
}

async function renderPanel() {
  const list = $("notifications-list");
  if (!list) return;
  list.textContent = "";
  try {
    const body = await apiFetch("/api/notifications");
    if (!body.data || !body.data.length) {
      const p = document.createElement("li");
      p.className = "notifications-empty";
      p.textContent = "No notifications.";
      list.appendChild(p);
      return;
    }
    for (const n of body.data) {
      const li = document.createElement("li");
      li.className = "notifications-item" + (n.read ? "" : " notifications-item--unread");
      const title = document.createElement("span");
      title.className = "notifications-item-title";
      title.textContent = n.title;
      const bodyEl = document.createElement("span");
      bodyEl.className = "notifications-item-body";
      bodyEl.textContent = n.body;
      const time = document.createElement("span");
      time.className = "notifications-item-time";
      time.textContent = new Date(n.created_at).toLocaleString();
      li.append(title, bodyEl, time);
      if (!n.read) {
        li.addEventListener("click", async () => {
          try {
            await apiFetch(`/api/notifications/${n.id}/read`, "POST");
            li.classList.remove("notifications-item--unread");
            refreshBadge();
          } catch (_e) {}
        });
      }
      list.appendChild(li);
    }
  } catch (_e) {}
}

function togglePanel() {
  const panel = $("notifications-panel");
  const bell = $("notifications-bell");
  if (!panel || !bell) return;
  panelOpen = !panelOpen;
  panel.hidden = !panelOpen;
  bell.setAttribute("aria-expanded", String(panelOpen));
  if (panelOpen) renderPanel();
}

export function initNotifications() {
  const bell = $("notifications-bell");
  if (!bell || bell.__notifWired) return;
  bell.__notifWired = true;
  bell.addEventListener("click", togglePanel);
  $("notifications-close")?.addEventListener("click", togglePanel);
  $("notifications-mark-all")?.addEventListener("click", async () => {
    try {
      await apiFetch("/api/notifications/read-all", "POST");
      renderPanel();
      refreshBadge();
    } catch (_e) {}
  });
  refreshBadge();
  // Poll every 30s for new notifications.
  setInterval(refreshBadge, 30000);
  // Refresh on WS events (reminders, schedule reports).
  document.addEventListener("nagent:activity-changed", refreshBadge);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initNotifications);
} else {
  initNotifications();
}
window.addEventListener("app-shell-mounted", initNotifications);
```

### E.7 Step 7 — Register script + CSS

In `index.html`, add the script near the other script tags:
```html
  <script type="module" src="/static/notifications.js"></script>
```

Append CSS to `style.css`:
```css
.notifications-panel { position: fixed; top: 0; right: 0; bottom: 0; width: 320px; background: var(--bg-elev); border-left: 1px solid var(--border); z-index: 1000; display: flex; flex-direction: column; }
.notifications-panel-head { display: flex; align-items: center; gap: 0.5rem; padding: 0.75rem; border-bottom: 1px solid var(--border); }
.notifications-panel-head h3 { flex: 1; margin: 0; font-size: 0.9rem; }
.notifications-list { flex: 1; overflow-y: auto; list-style: none; margin: 0; padding: 0.5rem; }
.notifications-item { display: flex; flex-direction: column; gap: 0.2rem; padding: 0.5rem; border-radius: 6px; cursor: pointer; font-size: 0.8rem; }
.notifications-item:hover { background: var(--bg-elev-2); }
.notifications-item--unread { border-left: 3px solid var(--accent); }
.notifications-item-title { font-weight: 600; }
.notifications-item-body { color: var(--fg-mute); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.notifications-item-time { font-size: 0.7rem; color: var(--fg-mute); }
.notifications-empty { color: var(--fg-mute); text-align: center; padding: 1rem; font-size: 0.85rem; }
```

### E.8 Step 8 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:
```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_html_has_notifications_bell_and_panel() {
    let base = serve_once().await;
    let html = reqwest::get(format!("{base}/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("id=\"notifications-bell\""), "missing #notifications-bell");
    assert!(html.contains("id=\"notifications-panel\""), "missing #notifications-panel");
    assert!(html.contains("/static/notifications.js"), "missing notifications.js script");
}
```

Add E2E tests in a new file `crates/nagent-server/tests/notifications_e2e.rs`
following the pattern from `audit_e2e.rs`:
- `GET /api/notifications` returns empty list + unread=0 for new user
- Insert a notification via the DB, then `GET` returns it
- `POST /api/notifications/{id}/read` marks it read
- `POST /api/notifications/read-all` marks all read
- Cross-user: user B cannot see user A's notifications

---

## Part F — N9: Extended global search (frontend-only, M)

### F.0 Current state (verified 2026-12-22)

| File | Lines | Key items |
| --- | --- | --- |
| `crates/nagent-server/src/static/command-palette.js` | 261 | `baseCommands` (47), `remoteCommands` (89), `render` (143), `open` (197) |
| S4 endpoint | — | `GET /v1/chat/search/messages?q=` (shipped in `2d85ff4`) |

The command palette already searches modes, settings sections, chat sessions,
tasks, and blueprints. The input handler calls `render()` on every keystroke
which filters the already-loaded `commands` array client-side.

**Goal**: when the user types a query that doesn't match any command, also
fetch and show message content matches (via S4 endpoint), document matches,
and skill matches — grouped by type below the command results.

### F.1 Step 1 — Add remote search to `command-palette.js`

In `crates/nagent-server/src/static/command-palette.js`, add a new function
**after** `remoteCommands` (after line 120):

```javascript
let searchResults = [];
let searchTimer = null;

async function searchEverything(q) {
  if (!q || q.length < 3) {
    searchResults = [];
    return;
  }
  const results = [];
  // Message content search (S4 endpoint).
  try {
    const resp = await fetch(`/v1/chat/search/messages?q=${encodeURIComponent(q)}`, {
      credentials: "same-origin",
    });
    if (resp.ok) {
      const body = await resp.json();
      for (const m of (body.data || []).slice(0, 10)) {
        results.push({
          group: "Messages",
          title: `${m.session_title}: ${m.snippet.slice(0, 60)}`,
          keywords: `message search ${m.snippet}`,
          run: () => {
            document.dispatchEvent(
              new CustomEvent("nagent:session-switch", { detail: { id: m.session_id } }),
            );
            setTimeout(() => {
              const el = document.querySelector(`[data-message-id="${m.id}"]`);
              if (el) el.scrollIntoView({ block: "center", behavior: "smooth" });
            }, 300);
          },
        });
      }
    }
  } catch (_e) {}
  // Skills search.
  try {
    const resp = await fetch("/api/skills", { credentials: "same-origin" });
    if (resp.ok) {
      const body = await resp.json();
      const ql = q.toLowerCase();
      for (const s of (body.data || [])) {
        if ((s.name || "").toLowerCase().includes(ql)
            || (s.description || "").toLowerCase().includes(ql)) {
          results.push({
            group: "Skills",
            title: s.name,
            keywords: `skill ${s.description || ""}`,
            run: () => router.go("settings", "skills"),
          });
        }
      }
    }
  } catch (_e) {}
  searchResults = results;
}

function scheduleSearch(q) {
  if (searchTimer) clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    searchEverything(q).then(() => {
      if (isOpen()) render();
    });
  }, 200);
}
```

### F.2 Step 2 — Merge search results into render

Find the `render()` function (line 143). After the `filtered` computation
(line ~148), add search results to the filtered list:

Find:
```javascript
  filtered = !q
    ? commands
    : commands.filter((c) =>
        `${c.group} ${c.title} ${c.keywords}`.toLowerCase().includes(q));
```

Replace with:
```javascript
  filtered = !q
    ? commands
    : commands.filter((c) =>
        `${c.group} ${c.title} ${c.keywords}`.toLowerCase().includes(q));
  // N9: append remote search results (messages, skills) below commands.
  if (q && q.length >= 3) {
    filtered = filtered.concat(searchResults);
  }
```

### F.3 Step 3 — Trigger search on input

Find the input event listener in `wire()` (around line 230):

```javascript
    input.addEventListener("input", () => {
      activeIndex = 0;
      render();
    });
```

Replace with:
```javascript
    input.addEventListener("input", () => {
      activeIndex = 0;
      render();
      scheduleSearch(input.value.trim());
    });
```

Also clear `searchResults` when the palette opens. Find the `open()` function
(line 197) and add `searchResults = [];` after `commands = baseCommands();`:

```javascript
  commands = baseCommands();
  searchResults = [];
  activeIndex = 0;
```

### F.4 Step 4 — Tests

Add to `crates/nagent-server/tests/static_assets.rs`:

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn command_palette_has_extended_search() {
    let base = serve_once().await;
    let js = reqwest::get(format!("{base}/static/command-palette.js"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        js.contains("searchEverything"),
        "command-palette.js is missing searchEverything — N9 not implemented."
    );
    assert!(
        js.contains("/v1/chat/search/messages"),
        "command-palette.js does not call the S4 message search endpoint."
    );
}
```

---

## Part G — Documentation sync (AGENTS.md §5, same commit)

### G.1 `docs/architecture.md`

- In the `mount_chat_sessions` bullet: add `` `GET /api/notifications*` (N7:
  notification center — list, mark-read, mark-all-read; persisted in the
  `notifications` table, pushed via `EventHub`) ``.
- In the `mount_sandboxes` bullet: add "the diff drawer supports j/k/a keyboard
  navigation (N6)".
- In the audit center row: add "tool result cards carry contextual quick actions
  (N13: copy error, retry, open in GitHub, copy PromQL)".

### G.2 `docs/ui_features.md`

- Discussion mode section: add bullets for quick actions on tool cards (N13),
  retry button on errored tools (N3), notification center bell (N7), extended
  command palette search (N9).
- Sandboxes section: add "diff drawer keyboard navigation: j/k to move between
  files, a to toggle all (N6)".
- Blueprints section: add "CI section shows log tail for failed jobs (N2)".

---

## Effort summary

| Part | Feature | Backend | Frontend | Effort | Depends on |
| --- | --- | --- | --- | --- | --- |
| A | N13 quick actions | None | `tools.js` + CSS | S | Nothing |
| B | N3 tool retry | None | `tools.js` (extends A) | S | Part A |
| C | N2 CI log tail | None | `index.html` + CSS | S | Nothing |
| D | N6 diff keyboard nav | None | `sandboxes-view.js` + CSS | S | Nothing |
| E | N7 notification center | Migration + repo + routes + EventHub wiring | `notifications.js` (new) + `index.html` + CSS | M | Nothing |
| F | N9 global search | None | `command-palette.js` | M | S4 endpoint (shipped) |
| G | Doc sync | — | — | XS | A–F |

Parts A, C, D, F are fully independent. Part B extends Part A. Part E is the
only one with backend changes.
