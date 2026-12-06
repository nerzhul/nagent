import { store, chatRuntime } from "/static/store.js";
import { loadHistory, saveHistory } from "/static/chat-sessions.js";
import { lazyEl } from "/static/chat/dom.js";

// Bridge between the reactive `store.chat.messages` list (rendered by
// the keyed `v-for` in `chat-messages-view.js`) and the localStorage
// history in `chat-sessions.js` (which stays the raw persistence
// layer). The store array is the render source of truth; every
// mutation path writes both (history for reloads, store for the
// vdom).

export const messagesEl = lazyEl("chat-messages");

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
  store.chat.messages = history.map((m) => ({ ...m, sessionId }));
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
