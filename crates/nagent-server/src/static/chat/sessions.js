import { chatRuntime } from "/static/store.js";
import { $ } from "/static/chat/dom.js";
import * as Documents from "/static/documents.js";
import {
  DEFAULT_TITLE,
  createSessionObj,
  deleteSession as storeDeleteSession,
  loadSessions,
  persistNewSession,
  setActiveId,
  sortedSessions,
} from "/static/chat-sessions.js";
import {
  deleteServerSession,
  mintServerSession,
  refreshSessionsFromServer,
} from "/static/chat/server-sync.js";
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
    setActiveId(fallback.id);
    return fallback.id;
  }
  return "";
}

export async function deleteSession(id) {
  storeDeleteSession(id);
  await deleteServerSession(id);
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

  void renderHistory(id);
  renderSessionList();
  Documents.setSessionId(id);
  inputEl().focus();
}

export async function newSession() {
  ensureDiscussionMode();
  const serverId = await mintServerSession();
  const session = createSessionObj(DEFAULT_TITLE, serverId || undefined);
  persistNewSession(session);

  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = session.id;
  setActiveId(session.id);
  renderSessionList();
  void renderHistory(session.id);

  Documents.setSessionId(session.id);
  inputEl().focus();
  return session;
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
  btn.addEventListener("click", () => { void newSession(); });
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
    await deleteSession(s.id);
    if (wasActive) {
      const remaining = sortedSessions(loadSessions());
      if (remaining.length > 0) {
        switchToSession(remaining[0].id);
      } else {
        await newSession();
      }
    } else {
      renderSessionList();
    }
  });
  document.addEventListener("nagent:chat-sessions-refreshed", () => {
    renderSessionList();
  });
}
wireSessionListEvents();

export function currentSessionId() {
  return chatRuntime.currentSessionId;
}

export async function initChatSessions() {
  await refreshSessionsFromServer();
  const sessions = sortedSessions(loadSessions());
  if (sessions.length > 0) {
    chatRuntime.currentSessionId = sessions[0].id;
    setActiveId(sessions[0].id);
  } else {
    const serverId = await mintServerSession();
    if (serverId) {
      const session = createSessionObj(DEFAULT_TITLE, serverId);
      persistNewSession(session);
      chatRuntime.currentSessionId = serverId;
      setActiveId(serverId);
    }
  }
  renderSessionList();
}
