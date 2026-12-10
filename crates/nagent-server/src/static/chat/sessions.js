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

const renderHistory = (...a) => chatRuntime.deps.renderHistory(...a);
const inputEl = () => $("chat-input");

function inflight() { return chatRuntime.inflight; }

export function activeSessionId() {
  const sessions = loadSessions();
  if (sessions.some((s) => s.id === chatRuntime.currentSessionId)) {
    return chatRuntime.currentSessionId;
  }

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
  if (!id) return;
  ensureDiscussionMode();
  if (id === chatRuntime.currentSessionId) return;

  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = id;
  setActiveId(id);

  renderHistory(id);
  renderSessionList();
  Documents.setSessionId(id);
  inputEl().focus();
}

export function newSession() {
  ensureDiscussionMode();
  const session = createSessionObj();
  persistNewSession(session);

  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = session.id;
  setActiveId(session.id);
  renderSessionList();
  renderHistory(session.id);

  Documents.setSessionId(session.id);
  inputEl().focus();
}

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
