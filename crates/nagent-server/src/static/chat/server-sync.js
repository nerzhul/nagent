import { store, chatRuntime } from "/static/store.js";
import { reloadActiveSessionIntoStore } from "/static/chat/messages.js";
import {
  DEFAULT_TITLE,
  loadSessions,
  saveSessions,
  saveHistory,
} from "/static/chat-sessions.js";

export function chatMessagesEnabled() {
  return Boolean(window.__nagentFeatures && window.__nagentFeatures.chat_messages);
}

function csrfHeaders() {
  return window.nagentAuth?.csrfHeaders?.() || {};
}

export async function refreshSessionsFromServer() {
  try {
    const resp = await fetch("/v1/chat/sessions");
    if (!resp.ok) return;
    const body = await resp.json();
    const rows = Array.isArray(body?.data) ? body.data : [];
    const sessions = rows
      .filter((r) => r && typeof r.id === "string")
      .map((r) => ({
        id: r.id,
        title: r.title || DEFAULT_TITLE,
        createdAt: Date.parse(r.created_at) || Date.now(),
        updatedAt: Date.parse(r.last_seen_at) || Date.now(),
      }));
    saveSessions(sessions);
    document.dispatchEvent(new CustomEvent("nagent:chat-sessions-refreshed"));
  } catch (_e) {}
}

export async function mintServerSession() {
  try {
    const resp = await fetch("/v1/chat/session", {
      method: "POST",
      headers: { "Content-Type": "application/json", ...csrfHeaders() },
      body: "{}",
    });
    if (!resp.ok) return null;
    const body = await resp.json();
    return body && typeof body.id === "string" ? body.id : null;
  } catch (_e) {
    return null;
  }
}

export async function renameServerSession(id, title) {
  try {
    const resp = await fetch(`/v1/chat/session/${encodeURIComponent(id)}/title`, {
      method: "PATCH",
      headers: { "Content-Type": "application/json", ...csrfHeaders() },
      body: JSON.stringify({ title }),
    });
    return resp.ok;
  } catch (_e) {
    return false;
  }
}

export async function deleteServerSession(id) {
  forgetHistoryFromServer(id);
  try {
    const resp = await fetch(`/v1/chat/session/${encodeURIComponent(id)}`, {
      method: "DELETE",
      headers: csrfHeaders(),
    });
    return resp.ok || resp.status === 404;
  } catch (_e) {
    return false;
  }
}

export async function fetchServerMessages(serverSid) {
  if (!chatMessagesEnabled() || !serverSid) return null;
  try {
    const resp = await fetch(`/v1/chat/session/${encodeURIComponent(serverSid)}/messages`);
    if (!resp.ok) return null;
    const body = await resp.json();
    return Array.isArray(body.data) ? body.data : null;
  } catch (_e) {
    return null;
  }
}

const loadedServerHistories = new Set();

export async function loadHistoryFromServer(uiSessionId) {
  if (!chatMessagesEnabled() || !uiSessionId) return;
  const rows = await fetchServerMessages(uiSessionId);
  if (rows === null) return;
  loadedServerHistories.add(uiSessionId);
  const records = rows.map((r) => ({
    id: r.id,
    role: r.role,
    content: r.content,
    ts: Date.parse(r.ts) || Date.now(),
    model: r.model ?? undefined,
    version: r.version ?? 1,
    reasoning: r.reasoning ?? undefined,
  }));
  saveHistory(uiSessionId, records);
}

export async function ensureHistoryFromServer(uiSessionId) {
  if (!chatMessagesEnabled() || !uiSessionId) return;
  if (loadedServerHistories.has(uiSessionId)) return;
  await loadHistoryFromServer(uiSessionId);
}

export function forgetHistoryFromServer(uiSessionId) {
  loadedServerHistories.delete(uiSessionId);
}

export async function refreshSessionFromServer(uiSessionId) {
  await loadHistoryFromServer(uiSessionId);
  if (store.chat.sessionId === uiSessionId) await reloadActiveSessionIntoStore(uiSessionId);
}

export async function serverSidForUiSession(uiSessionId) {
  return uiSessionId || "";
}

export async function currentServerSid() {
  const id = chatRuntime.currentSessionId || "";
  if (id) return id;
  const sessions = loadSessions();
  if (sessions.length) return sessions[0].id;
  return (await mintServerSession()) || "";
}

export const getServerSessionId = currentServerSid;

export async function ensureServerSessionId() {
  return currentServerSid();
}

export async function refreshServerSessionId() {
  await refreshSessionsFromServer();
  return currentServerSid();
}

export async function editMessageOnServer(_sessionId, messageId, content, version) {
  if (!chatMessagesEnabled()) {
    return { id: messageId, content, version };
  }
  const serverSid = await serverSidForUiSession(_sessionId);
  const resp = await fetch(
    `/v1/chat/session/${encodeURIComponent(serverSid)}/messages/${encodeURIComponent(messageId)}`,
    {
      method: "PATCH",
      headers: {
        "Content-Type": "application/json",
        ...csrfHeaders(),
      },
      body: JSON.stringify({ content, version }),
    },
  );
  if (!resp.ok) {
    const err = await asHttpError(resp, "editMessageOnServer");
    err.status = resp.status;
    throw err;
  }
  return await resp.json();
}

export async function asHttpError(resp, ctx) {
  const body = await resp.text().catch(() => "");
  return new Error(`${ctx}: HTTP ${resp.status} ${body}`);
}
