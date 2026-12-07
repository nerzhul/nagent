import { chatRuntime } from "/static/store.js";
import { $ } from "/static/chat/dom.js";
import * as Documents from "/static/documents.js";
import {
  DEFAULT_TITLE,
  createSessionObj,
  deleteSession as storeDeleteSession,
  getActiveId,
  loadSessions,
  persistNewSession,
  setActiveId,
  sortedSessions,
} from "/static/chat-sessions.js";
import { resetTurnQueue } from "/static/chat/stream.js";

// Session sidebar cluster (6c-2): the active-session binding lives in
// `chatRuntime.currentSessionId` (plain, not reactive); the message
// list itself moved to `store.chat` (see chat/messages.js). Cross-module
// calls (`renderHistory`) go through `chatRuntime.deps`.

const renderHistory = (...a) => chatRuntime.deps.renderHistory(...a);
const inputEl = () => $("chat-input");

function inflight() { return chatRuntime.inflight; }

export function activeSessionId() {
  const sessions = loadSessions();
  if (sessions.some((s) => s.id === chatRuntime.currentSessionId)) {
    return chatRuntime.currentSessionId;
  }
  // Fallback: most-recent first, else create. `sortedSessions` is
  // safe on an empty array.
  const sorted = sortedSessions(sessions);
  const fallback = sorted[0] || null;
  if (fallback) {
    chatRuntime.currentSessionId = fallback.id;
    setActiveId(chatRuntime.currentSessionId);
    return chatRuntime.currentSessionId;
  }
  const fresh = createSessionObj();
  persistNewSession(fresh);
  chatRuntime.currentSessionId = fresh.id;
  setActiveId(chatRuntime.currentSessionId);
  renderSessionList();
  return chatRuntime.currentSessionId;
}

export function deleteSession(id) {
  // The store handles the storage side; we additionally clear the
  // active-id pointer so a follow-up call to `activeSessionId()` picks
  // a replacement from whatever's left.
  storeDeleteSession(id);
  if (chatRuntime.currentSessionId === id) {
    chatRuntime.currentSessionId = "";
    setActiveId("");
  }
}

function ensureDiscussionMode() {
  if (globalThis.__nagentMode?.current?.() === "discussion") return;
  const router = globalThis.__nagentRouter;
  if (router && router.go) router.go("discussion", "");
  else globalThis.__nagentMode?.show?.("discussion");
}

export function switchToSession(id) {
  if (!id || id === chatRuntime.currentSessionId) return;
  ensureDiscussionMode();
  // Tear down the current reply (if any) and drop anything queued for
  // the previous session. The `finally` block in `streamReply` writes
  // the abort marker to the *previous* session via the captured
  // session id, so the user sees the partial reply in the
  // conversation they actually addressed.
  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = id;
  setActiveId(id);
  // Re-render the message list from the new session's history (a keyed
  // vdom swap — no full DOM wipe). The streaming UI is already torn
  // down by the abort path; we just need to swap the bubbles.
  renderHistory(id);
  renderSessionList();
  Documents.setSessionId(id);
  inputEl().focus();
}

export function newSession() {
  ensureDiscussionMode();
  const session = createSessionObj();
  persistNewSession(session);
  // Same teardown as a switch — the user is moving away from whatever
  // is on screen, so an in-flight reply is interrupted.
  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = session.id;
  setActiveId(session.id);
  renderSessionList();
  renderHistory(session.id);
  // New session = empty document list. `setSessionId` triggers
  // a refresh in `documents.js`.
  Documents.setSessionId(session.id);
  inputEl().focus();
}

// The sidebar list is rendered by the `#app-sidebar` Vue app
// (app-sidebar.js), which owns `window.__nagentSessionList`; the
// delete-confirm flow lives in wireSessionListEvents' event handler.
// The last render is also stashed on `window.__nagentSessionListSnapshot`
// so a view that mounts AFTER this call (listener-order race at boot)
// can still pick up the current list instead of rendering empty.
export function renderSessionList() {
  const sessions = sortedSessions(loadSessions());
  window.__nagentSessionListSnapshot = {
    sessions,
    active: chatRuntime.currentSessionId,
  };
  window.__nagentSessionList?.setSessions(sessions, chatRuntime.currentSessionId);
}

export function wireChatSidebarOnce() {
  const btn = document.getElementById("chat-new-session");
  if (!btn || btn.__nagentWired) return;
  btn.__nagentWired = true;
  btn.addEventListener("click", newSession);
}
window.addEventListener("app-shell-mounted", wireChatSidebarOnce);
// The `#app-sidebar` Vue mount recreates the sidebar's child nodes, so
// the fresh `#chat-new-session` button needs its listener re-attached
// once the Vue app has mounted.
document.addEventListener("nagent:sidebar-vue-mounted", wireChatSidebarOnce);
wireChatSidebarOnce();

export function wireSessionListEvents() {
  if (window.__nagentSessionListEventsWired) return;
  window.__nagentSessionListEventsWired = true;
  document.addEventListener("nagent:session-switch", (ev) => {
    const id = ev.detail && ev.detail.id;
    if (id) switchToSession(id);
  });
  document.addEventListener("nagent:session-delete", async (ev) => {
    const s = ev.detail || {};
    if (!(await window.nagentConfirm(`Delete “${s.title || DEFAULT_TITLE}”?`))) return;
    const wasActive = s.id === chatRuntime.currentSessionId;
    deleteSession(s.id);
    if (wasActive) {
      const remaining = sortedSessions(loadSessions());
      if (remaining.length > 0) {
        switchToSession(remaining[0].id);
      } else {
        newSession();
      }
    } else {
      renderSessionList();
    }
  });
}
wireSessionListEvents();

export function currentSessionId() {
  return chatRuntime.currentSessionId;
}

export function initFromStorage() {
  chatRuntime.currentSessionId = getActiveId();
}
