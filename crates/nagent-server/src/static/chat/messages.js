import { store, chatRuntime } from "/static/store.js";
import { loadHistory, saveHistory } from "/static/chat-sessions.js";
import { ensureHistoryFromServer } from "/static/chat/server-sync.js";
import { $ } from "/static/chat/dom.js";
import { webFetchCitation } from "/static/chat/text.js";
import { getPinnedMessages } from "/static/chat/prefs.js";

export const messagesEl = () => $("chat-messages");

export function mintMessageId() {
  return (typeof crypto !== "undefined" && crypto.randomUUID)
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export function bubbleElFor(messageId) {
  const host = document.getElementById("chat-messages");
  if (!host || !messageId) return null;
  return host.querySelector(`.chat-message[data-message-id="${CSS.escape(messageId)}"]`);
}

export function scrollMessagesToBottom() {
  const el = document.getElementById("chat-messages");
  if (!el) return;
  const last = el.lastElementChild;
  if (last) last.scrollIntoView({ block: "end", behavior: "instant" });
}

export async function loadSessionIntoStore(sessionId) {
  await ensureHistoryFromServer(sessionId);
  let history = loadHistory(sessionId);
  let mintedAny = false;
  history = history.map((m) => {
    if (m.id) return m;
    mintedAny = true;
    return { ...m, id: mintMessageId(), version: m.version ?? 1 };
  });
  if (mintedAny) saveHistory(sessionId, history);
  store.chat.streaming = null;
  store.chat.sessionId = sessionId;
  store.chat.pinned = getPinnedMessages(sessionId);
  store.chat.paused = false;
  store.chat.pauseReason = "";
  const merged = [];
  for (const m of history) {
    if (m.role === "tool") {
      const tcId = m.tool_call_id || "";
      for (let i = merged.length - 1; i >= 0; i -= 1) {
        const prev = merged[i];
        if (prev.role === "tool") continue;
        if (prev.role === "assistant" && Array.isArray(prev.tool_calls)) {
          if (!prev.tool_results) prev.tool_results = {};
          prev.tool_results[tcId] = {
            name: m.name || "",
            ok: m.needs_approval !== true,
            summary: m.summary || "",
            content: m.content || "",
            needs_approval: m.needs_approval === true,
            prompt: m.prompt || null,
            decision: m.decision || null,
            duration_ms: typeof m.duration_ms === "number" ? m.duration_ms : undefined,
          };
          if (m.name === "web_fetch" && m.needs_approval !== true) {
            const tc = prev.tool_calls.find((t) => t && t.id === tcId);
            let args = {};
            try {
              args = JSON.parse(tc?.function?.arguments || "{}");
            } catch (_e) {
              args = {};
            }
            const citation = webFetchCitation(args, m.content);
            if (citation) {
              if (!Array.isArray(prev.citations)) prev.citations = [];
              if (!prev.citations.some((c) => c && c.url === citation.url)) {
                prev.citations.push(citation);
              }
            }
          }
          if (m.needs_approval === true) {
            prev.paused = true;
            store.chat.paused = true;
            store.chat.pauseReason = m.content || "";
          }
        }
        break;
      }
      continue;
    }
    const row = { ...m, sessionId };
    const isToolRound = m.role === "assistant"
      && !(m.content || "").trim()
      && Array.isArray(m.tool_calls) && m.tool_calls.length > 0;
    if (isToolRound) {
      let target = null;
      for (let i = merged.length - 1; i >= 0; i -= 1) {
        const prev = merged[i];
        if (prev.role === "tool") continue;
        if (prev.role === "assistant"
            && !(prev.content || "").trim()
            && Array.isArray(prev.tool_calls) && prev.tool_calls.length > 0) {
          target = prev;
        }
        break;
      }
      if (target) {
        target.tool_calls = [...target.tool_calls, ...row.tool_calls];
        continue;
      }
      merged.push(row);
      continue;
    }
    if (m.role === "assistant" && (m.content || "").trim()) {
      let target = null;
      for (let i = merged.length - 1; i >= 0; i -= 1) {
        const prev = merged[i];
        if (prev.role === "tool") continue;
        if (prev.role === "assistant"
            && !(prev.content || "").trim()
            && Array.isArray(prev.tool_calls) && prev.tool_calls.length > 0) {
          target = prev;
        }
        break;
      }
      if (target) {
        target.content = row.content;
        target.id = row.id ?? target.id;
        target.model = row.model ?? target.model;
        target.reasoning = row.reasoning ?? target.reasoning;
        target.reasoningMs = row.reasoningMs ?? target.reasoningMs;
        target.version = row.version ?? target.version;
        continue;
      }
    }
    merged.push(row);
  }
  store.chat.messages = merged;
  store.chat.rev += 1;
}

export function pushViewMessage(record) {
  if (!record || !record.sessionId) return;
  if (store.chat.sessionId !== record.sessionId) return;
  store.chat.messages.push(record);
}

export async function reloadActiveSessionIntoStore(sessionId) {
  if (store.chat.sessionId !== sessionId) return;
  await loadSessionIntoStore(sessionId);
}

export function findViewMessage(messageId) {
  return store.chat.messages.find((m) => m.id === messageId) || null;
}

export function findViewMessageByToolCall(toolCallId) {
  if (!toolCallId) return null;
  return store.chat.messages.find(
    (m) => Array.isArray(m.tool_calls) && m.tool_calls.some((tc) => tc && tc.id === toolCallId),
  ) || null;
}

export function setStreaming(record) {
  store.chat.streaming = record;
}

export function bumpRev() {
  store.chat.rev += 1;
}

export function activeSessionId() {
  return chatRuntime.deps.activeSessionId
    ? chatRuntime.deps.activeSessionId()
    : chatRuntime.currentSessionId;
}
