import { getServerSessionId } from "/static/chat/server-session.js";
import {
  isMigrated,
  loadHistory,
  loadSessions,
  markMigrated,
} from "/static/chat-sessions.js";

export function chatMessagesEnabled() {
  return Boolean(window.__nagentFeatures && window.__nagentFeatures.chat_messages);
}

export async function appendMessageToServer(_sessionId, msg) {
  if (!chatMessagesEnabled()) return null;
  if (!msg.content || !msg.content.trim()) return null;
  const serverSid = await getServerSessionId();
  const resp = await fetch(`/v1/chat/session/${serverSid}/messages`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...window.nagentAuth?.csrfHeaders(),
    },
    body: JSON.stringify({
      role: msg.role,
      content: msg.content,
      model: msg.model || null,
      reasoning: msg.reasoning || undefined,
      // Stored so the reasoning pill keeps "Thought for 9s" after a
      // reload instead of falling back to a bare "Reasoning" label.
      reasoning_ms: msg.reasoningMs ?? undefined,
    }),
  });
  if (!resp.ok) {
    throw await asHttpError(resp, "appendMessageToServer");
  }
  const body = await resp.json();
  return body.id || null;
}

export async function editMessageOnServer(_sessionId, messageId, content, version) {
  if (!chatMessagesEnabled()) {
    return { id: messageId, content, version };
  }
  const serverSid = await getServerSessionId();
  const resp = await fetch(
    `/v1/chat/session/${serverSid}/messages/${messageId}`,
    {
      method: "PATCH",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
      body: JSON.stringify({ content, version }),
    },
  );
  if (!resp.ok) {
    throw await asHttpError(resp, "editMessageOnServer");
  }
  return await resp.json();
}

export async function asHttpError(resp, ctx) {
  const body = await resp.text().catch(() => "");
  const e = new Error(`${ctx}: HTTP ${resp.status} ${body}`);
  e.status = resp.status;
  e.body = body;
  return e;
}

export async function migrateSessionToServer(sessionId) {
  if (!chatMessagesEnabled()) return;
  if (isMigrated(sessionId)) return;
  const history = loadHistory(sessionId);
  if (!history.length) {
    markMigrated(sessionId);
    return;
  }
  const serverSid = await getServerSessionId();
  for (const msg of history) {
    if (!msg.role || !["user", "assistant", "system"].includes(msg.role)) {
      continue;
    }
    try {
      await fetch(`/v1/chat/session/${serverSid}/messages`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: JSON.stringify({
          role: msg.role,
          content: msg.content || "",
          model: msg.model || null,
          reasoning: msg.reasoning || undefined,
        }),
      });
    } catch (e) {
      console.warn("chat.js: migrateSessionToServer POST failed", e);
      return;
    }
  }
  markMigrated(sessionId);
}

export async function migrateAllSessionsToServer() {
  if (!chatMessagesEnabled()) return;
  const sessions = loadSessions();
  for (const s of sessions) {
    if (!isMigrated(s.id)) {
      await migrateSessionToServer(s.id);
    }
  }
}
