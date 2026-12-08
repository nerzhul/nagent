import { store, chatRuntime } from "/static/store.js";
import { loadHistory, saveHistory } from "/static/chat-sessions.js";
import { $ } from "/static/chat/dom.js";

// Bridge between the reactive `store.chat.messages` list (rendered by
// the keyed `v-for` in `chat-messages-view.js`) and the localStorage
// history in `chat-sessions.js` (which stays the raw persistence
// layer). The store array is the render source of truth; every
// mutation path writes both (history for reloads, store for the
// vdom).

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
  if (el) el.scrollTop = el.scrollHeight;
}

// Load a session's history into the store, minting ids on legacy rows
// exactly like the old `renderHistory` did. Replaces the whole array
// and bumps `rev` so the view re-syncs decorations; also clears any
// in-flight streaming island (a session switch always tears the
// stream down first).
//
// Consecutive tool rounds of one stream (`assistant` rows with empty
// content + `tool_calls`, separated only by `role: "tool"` rows) are
// merged into a single view record: live streaming parks every tool
// call of the stream in the one island bubble, and rehydrating each
// history row as its own bubble would split that stack back out at
// stream end / approval pause.
export function loadSessionIntoStore(sessionId) {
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
  store.chat.paused = false;
  store.chat.pauseReason = "";
  const merged = [];
  for (const m of history) {
    if (m.role === "tool") {
      // Tool-result rows ride on the preceding assistant tool-round
      // record as `tool_results[tool_call_id]`; the keyed v-for never
      // renders them directly (the view filters `role: "tool"` out).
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
          };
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

// Push a committed message onto the store list — only when the record
// belongs to the session currently displayed, so an aborted stream
// that finishes after a session switch cannot bleed into the new
// session's view.
export function pushViewMessage(record) {
  if (!record || !record.sessionId) return;
  if (store.chat.sessionId !== record.sessionId) return;
  store.chat.messages.push(record);
}

// Replace the store list with the persisted history of `sessionId`
// (used at stream end so tool-call rows persisted mid-stream appear
// as bubbles once, through the vdom, instead of per-token wipes).
export function reloadActiveSessionIntoStore(sessionId) {
  if (store.chat.sessionId !== sessionId) return;
  loadSessionIntoStore(sessionId);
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
