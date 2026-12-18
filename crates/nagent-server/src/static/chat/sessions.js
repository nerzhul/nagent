import { chatRuntime } from "/static/store.js";
import { $ } from "/static/chat/dom.js";
import * as Documents from "/static/documents.js";
import { isWired, markWired } from "/static/wired.js";
import { mode } from "/static/mode.js";
import { router } from "/static/router.js";
import {
  DEFAULT_TITLE,
  CHAT_MODEL_KEY,
  createSessionObj,
  deleteSession as storeDeleteSession,
  loadSelectedModel,
  loadSessions,
  persistNewSession,
  setActiveId,
  setSessionArchived,
  sortedSessions,
  setSessionListSnapshot,
  sessionListSink,
} from "/static/chat-sessions.js";
import {
  archiveServerSession,
  deleteServerSession,
  mintServerSession,
  refreshSessionsFromServer,
} from "/static/chat/server-sync.js";
import { resetTurnQueue } from "/static/chat/stream.js";
import { lsGetSession } from "/static/chat/prefs.js";
import { syncModelButton } from "/static/chat-model-combo.js";

const renderHistory = (...a) => chatRuntime.deps.renderHistory(...a);
const inputEl = () => $("chat-input");

export function syncComposerModel(sessionId) {
  const select = $("chat-model");
  if (!select) return;
  const candidate = lsGetSession(CHAT_MODEL_KEY, sessionId) || loadSelectedModel();
  if (!candidate) return;
  const exists = Array.from(select.options).some((o) => o.value === candidate);
  if (!exists) return;
  if (select.value !== candidate) select.value = candidate;
  syncModelButton();
}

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
  if (mode.current() === "discussion") return;
  router.go("discussion", "");
}

function syncHashToSession(id) {
  router.replace(router.routeFor("discussion", id));
}

export function switchToSession(id) {
  if (!id) return;
  ensureDiscussionMode();
  syncHashToSession(id);
  if (id === chatRuntime.currentSessionId) return;

  const inf = inflight();
  if (inf) inf.controller.abort();
  resetTurnQueue();
  chatRuntime.currentSessionId = id;
  setActiveId(id);
  syncComposerModel(id);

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
  syncHashToSession(session.id);
  syncComposerModel(session.id);
  renderSessionList();
  void renderHistory(session.id);

  Documents.setSessionId(session.id);
  inputEl().focus();
  return session;
}

export function renderSessionList() {
  const sessions = sortedSessions(loadSessions());
  setSessionListSnapshot({
    sessions,
    active: chatRuntime.currentSessionId,
  });
  sessionListSink.current?.setSessions(sessions, chatRuntime.currentSessionId);
}

export function wireChatSidebarOnce() {
  const btn = document.getElementById("chat-new-session");
  if (!btn || isWired(btn)) return;
  markWired(btn);
  btn.addEventListener("click", () => { void newSession(); });
}
window.addEventListener("app-shell-mounted", wireChatSidebarOnce);

document.addEventListener("nagent:sidebar-vue-mounted", wireChatSidebarOnce);
wireChatSidebarOnce();

let sessionListEventsWired = false;

export function wireSessionListEvents() {
  if (sessionListEventsWired) return;
  sessionListEventsWired = true;
  document.addEventListener("nagent:session-switch", (ev) => {
    const id = ev.detail && ev.detail.id;
    if (!id) return;
    void chatSessionsReady().then(() => {
      if (loadSessions().some((s) => s.id === id)) switchToSession(id);
    });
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
  document.addEventListener("nagent:session-archive", async (ev) => {
    const s = ev.detail || {};
    if (!s.id) return;
    setSessionArchived(s.id, s.archived);
    renderSessionList();
    await archiveServerSession(s.id, s.archived);
    await refreshSessionsFromServer();
  });
  document.addEventListener("nagent:session-summarize", async (ev) => {
    const s = ev.detail || {};
    if (!s.id) return;
    try {
      const resp = await fetch(`/v1/chat/session/${encodeURIComponent(s.id)}/digest`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", ...(window.nagentAuth?.csrfHeaders?.() || {}) },
        body: "{}",
      });
      if (resp.ok) {
        window.showToast?.("Session digest refreshed.", "success");
      } else if (resp.status === 409) {
        window.showToast?.("This session has nothing to summarize yet.", "error");
      } else if (resp.status === 503) {
        window.showToast?.("Digest subsystem unavailable.", "error");
      } else {
        window.showToast?.("The summarizer failed — retry.", "error");
      }
    } catch (_e) {
      window.showToast?.("The summarizer failed — retry.", "error");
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

let initPromise = null;
export function chatSessionsReady() {
  if (!initPromise) initPromise = initChatSessions();
  return initPromise;
}

export async function initChatSessions() {
  await refreshSessionsFromServer();
  const sessions = sortedSessions(loadSessions());
  let active = sessions.find((s) => !s.archived) || sessions[0] || null;
  if (!active) {
    const serverId = await mintServerSession();
    if (serverId) {
      active = createSessionObj(DEFAULT_TITLE, serverId);
      persistNewSession(active);
    }
  }
  const parts = (location.hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
  const hashSid = parts[0] === "discussion" ? parts[1] || "" : "";
  if (hashSid) {
    const fromHash = sessions.find((s) => s.id === hashSid);
    if (fromHash) active = fromHash;
  }
  if (active) {
    chatRuntime.currentSessionId = active.id;
    setActiveId(active.id);
    syncHashToSession(active.id);
    syncComposerModel(active.id);
  }
  renderSessionList();
}
