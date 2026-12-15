import { store, chatRuntime } from "/static/store.js";
import { featuresReady } from "/static/chat/features.js";
import { reloadActiveSessionIntoStore } from "/static/chat/messages.js";
import { chatSessionsReady } from "/static/chat/sessions.js";
import {
  DEFAULT_TITLE,
  loadHistory,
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
    const resp = await fetch("/v1/chat/sessions?include_archived=true");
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
        archived: r.archived === true,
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

export async function archiveServerSession(id, archived) {
  try {
    const resp = await fetch(`/v1/chat/session/${encodeURIComponent(id)}/archive`, {
      method: "PATCH",
      headers: { "Content-Type": "application/json", ...csrfHeaders() },
      body: JSON.stringify({ archived: !!archived }),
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

export async function searchServerMessages(serverSid, q) {
  if (!chatMessagesEnabled() || !serverSid || !q) return null;
  try {
    const resp = await fetch(
      `/v1/chat/session/${encodeURIComponent(serverSid)}/messages?q=${encodeURIComponent(q)}`,
    );
    if (!resp.ok) return null;
    const body = await resp.json();
    return Array.isArray(body.data) ? body.data : null;
  } catch (_e) {
    return null;
  }
}

async function fetchServerToolEvents(serverSid) {
  if (!chatMessagesEnabled() || !serverSid) return null;
  try {
    const resp = await fetch(`/v1/chat/session/${encodeURIComponent(serverSid)}/tool-events`);
    if (!resp.ok) return null;
    const body = await resp.json();
    return Array.isArray(body.data) ? body.data : null;
  } catch (_e) {
    return null;
  }
}

const loadedServerHistories = new Set();

export async function loadHistoryFromServer(uiSessionId) {
  await featuresReady();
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
    blocks: Array.isArray(r.blocks) ? r.blocks : undefined,
  }));
  const serverIds = new Set(records.map((r) => r.id));
  const localHistory = loadHistory(uiSessionId);
  const localById = new Map();
  for (const m of localHistory) {
    if (m.id) localById.set(m.id, m);
  }
  const orphans = [];
  for (let i = 0; i < localHistory.length; i += 1) {
    const m = localHistory[i];
    if (m.id && serverIds.has(m.id)) continue;
    const hasCalls = Array.isArray(m.tool_calls) && m.tool_calls.length > 0;
    if (!hasCalls) {
      if (m.id) orphans.push(m);
      continue;
    }
    const anchor = anchorForToolRow(records, localHistory, i);
    if (!anchor) {
      if (m.id) orphans.push(m);
      continue;
    }
    anchor.tool_calls = [...(anchor.tool_calls || []), ...m.tool_calls];
    if (m.tool_results) {
      anchor.tool_results = { ...(anchor.tool_results || {}), ...m.tool_results };
    }
  }
  for (const rec of records) {
    const local = localById.get(rec.id);
    if (!local) continue;
    if (Array.isArray(local.tool_calls) && local.tool_calls.length > 0) {
      rec.tool_calls = [...(rec.tool_calls || []), ...local.tool_calls];
    }
    if (local.tool_results) {
      rec.tool_results = { ...(rec.tool_results || {}), ...local.tool_results };
    }
  }
  const merged = [...records, ...orphans].sort((a, b) => (a.ts || 0) - (b.ts || 0));
  saveHistory(uiSessionId, merged);
  await mergeServerToolEvents(uiSessionId, merged);
}

function anchorForToolRow(records, localHistory, index) {
  const assistants = records.filter((r) => r.role === "assistant");
  if (assistants.length === 0) return null;
  let turnStartTs = 0;
  for (let i = index - 1; i >= 0; i -= 1) {
    if (localHistory[i]?.role === "user") {
      turnStartTs = localHistory[i].ts || 0;
      break;
    }
  }
  if (turnStartTs > 0) {
    const after = assistants.filter((r) => (r.ts || 0) >= turnStartTs);
    if (after.length > 0) return after[0];
  }
  return assistants[assistants.length - 1];
}

function summaryFromPayload(payload) {
  try {
    const parsed = JSON.parse(payload);
    if (parsed && typeof parsed === "object" && typeof parsed.summary === "string") {
      return parsed.summary;
    }
  } catch (_e) {
    return "";
  }
  return "";
}

async function mergeServerToolEvents(uiSessionId, messages) {
  const events = await fetchServerToolEvents(uiSessionId);
  if (!events || events.length === 0) return;
  const assistantCalls = new Map();
  for (const m of messages) {
    if (m.role !== "assistant" || !Array.isArray(m.tool_calls)) continue;
    for (const tc of m.tool_calls) {
      if (tc && tc.id) assistantCalls.set(tc.id, m);
    }
  }
  let touched = false;
  for (const ev of events) {
    let target = assistantCalls.get(ev.tool_call_id);
    if (!target) {
      const evTs = Date.parse(ev.ts) || 0;
      target = messages
        .filter((m) => m.role === "assistant" && (m.ts || 0) <= evTs)
        .pop() || messages.find((m) => m.role === "assistant");
      if (!target) continue;
      target.tool_calls = Array.isArray(target.tool_calls) ? target.tool_calls : [];
      target.tool_calls.push({
        id: ev.tool_call_id,
        type: "function",
        function: { name: ev.name || "", arguments: "{}" },
      });
      assistantCalls.set(ev.tool_call_id, target);
    }
    if (!target.tool_results) target.tool_results = {};
    const prior = target.tool_results[ev.tool_call_id] || {};
    target.tool_results[ev.tool_call_id] = {
      ...prior,
      name: ev.name || "",
      ok: ev.ok === true,
      summary: prior.summary || summaryFromPayload(ev.content_full ?? ""),
      content: ev.content_full ?? "",
      duration_ms: typeof ev.duration_ms === "number" ? ev.duration_ms : prior.duration_ms,
      decision: ev.decision ?? null,
    };
    touched = true;
  }
  if (touched) saveHistory(uiSessionId, messages);
}

export async function ensureHistoryFromServer(uiSessionId) {
  await featuresReady();
  if (!chatMessagesEnabled() || !uiSessionId) return;
  if (loadedServerHistories.has(uiSessionId)) return;
  await loadHistoryFromServer(uiSessionId);
}

export function isHistoryLoadedFromServer(uiSessionId) {
  return loadedServerHistories.has(uiSessionId);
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
  await chatSessionsReady();
  const id = chatRuntime.currentSessionId || "";
  if (id) return id;
  const sessions = loadSessions();
  if (sessions.length) return sessions[0].id;
  return "";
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
