import { nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store, chatRuntime } from "/static/store.js";
import {
  messagesEl,
  bubbleElFor,
  mintMessageId,
  pushViewMessage,
  loadSessionIntoStore,
  findViewMessage,
  setStreaming,
  bumpRev,
  scrollMessagesToBottom,
} from "/static/chat/messages.js";
import { lazyEl } from "/static/chat/dom.js";
import {
  DEFAULT_TITLE,
  TITLE_MAX,
  createSessionObj,
  deriveTitle,
  loadHistory,
  loadSessions,
  markMigrated,
  persistNewSession,
  renameSession,
  saveHistory,
  saveSelectedModel,
  touchSession,
} from "/static/chat-sessions.js";
import {
  appendMessageToServer,
  chatMessagesEnabled,
  editMessageOnServer,
} from "/static/chat/server-sync.js";
import {
  getServerSessionId,
  adoptServerSessionId,
} from "/static/chat/server-session.js";
import { refreshExportMenuVisibility } from "/static/chat/session-export.js";
import { syncModelButton } from "/static/chat/model-combo.js";
import { nagentFeatures } from "/static/chat/features.js";
import { computeForkPrefix } from "/static/chat-fork-core.js";
import { refreshReplayButtonVisibility } from "/static/chat/tts.js";
import {
  detectFirstUrl,
  extractErrorBodyJson,
  safeHostOf,
  truncateSummary,
} from "/static/chat/text.js";
import {
  markdownToHtml,
  decorateSafeLinks,
  renderMathInDom,
} from "/static/vue-components.js";
import { safeHttpsUrl } from "/static/vue-support.js";

// Render cluster (6c-2): the markdown pipeline, the per-bubble action
// buttons / inline edit / fork / regenerate, and the store-driven
// message list (`appendBubble` pushes a record into `store.chat.messages`
// instead of appending DOM; `chat-messages-view.js` renders the keyed
// v-for and calls `syncMessagesDom` after every change to re-attach the
// imperative decorations). Cross-module calls go through
// `chatRuntime.deps` (wired by chat.js).

const replayMessage = (...a) => chatRuntime.deps.replayMessage(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const enqueueTurn = (...a) => chatRuntime.deps.enqueueTurn(...a);
const streamReply = (...a) => chatRuntime.deps.streamReply(...a);
const switchToSession = (...a) => chatRuntime.deps.switchToSession(...a);
const renderSessionList = (...a) => chatRuntime.deps.renderSessionList(...a);
const appendToolBubble = (...a) => chatRuntime.deps.appendToolBubble(...a);
const resolveToolBubble = (...a) => chatRuntime.deps.resolveToolBubble(...a);
const rehydratePausedState = (...a) => chatRuntime.deps.rehydratePausedState(...a);

const modelEl = lazyEl("chat-model");

const HLJS_AVAILABLE = typeof window.hljs?.highlightElement === "function";

function decorateCodeBlocks(root) {
  if (!root || typeof root.querySelectorAll !== "function") return;
  for (const pre of root.querySelectorAll("pre")) {
    if (pre.querySelector(":scope > .code-copy-btn")) continue;
    const code = pre.querySelector(":scope > code");
    if (code && HLJS_AVAILABLE) {
      const langMatch = /(?:^|\\s)language-([a-z0-9+#-]+)/i.exec(code.className || "");
      const lang = langMatch ? langMatch[1].toLowerCase() : null;
      try {
        if (lang && window.hljs.getLanguage(lang)) {
          window.hljs.highlightElement(code);
        } else if (!lang && code.textContent && code.textContent.trim()) {
          const result = window.hljs.highlightAuto(code.textContent);
          code.innerHTML = result.value;
          code.classList.add("hljs");
        }
      } catch (e) {
        console.warn("hljs highlight failed:", e);
      }
    }
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "code-copy-btn";
    btn.setAttribute("aria-label", "Copy code");
    btn.title = "Copy code";
    btn.innerHTML = `
      <svg class="code-copy-icon-idle" viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
        <path d="M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z" fill="currentColor"/>
      </svg>
      <svg class="code-copy-icon-ok" viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
        <path d="M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z" fill="currentColor"/>
      </svg>`;
    btn.addEventListener("click", async (ev) => {
      ev.stopPropagation();
      const text = code ? code.textContent || "" : pre.textContent || "";
      let ok = true;
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(text);
        } else {
          const ta = document.createElement("textarea");
          ta.value = text;
          ta.setAttribute("readonly", "");
          ta.style.position = "absolute";
          ta.style.left = "-9999px";
          document.body.appendChild(ta);
          ta.select();
          ok = document.execCommand("copy");
          document.body.removeChild(ta);
        }
      } catch (e) {
        console.warn("code copy failed", e);
        ok = false;
      }
      btn.classList.toggle("code-copy-btn--ok", ok);
      btn.setAttribute("aria-label", ok ? "Copied" : "Copy failed");
      btn.title = ok ? "Copied" : "Copy failed";
      if (btn._copyFlashTimer) clearTimeout(btn._copyFlashTimer);
      btn._copyFlashTimer = setTimeout(() => {
        btn.classList.remove("code-copy-btn--ok");
        btn.setAttribute("aria-label", "Copy code");
        btn.title = "Copy code";
        btn._copyFlashTimer = null;
      }, 1400);
    });
    pre.appendChild(btn);
  }
}

// Imperative markdown render for the streaming island only: the
// committed bubbles render through the `Markdown` component in the
// view, but the island's vnode has no children, so per-token
// `innerHTML` writes here never fight the vdom. The re-attach block
// below only matters for the island (6c-3 replaces it with bubble
// sub-components).
export function applyMarkdown(bubbleEl, text) {
  // Cache the raw markdown source on the bubble so the A9 copy
  // button always has the latest text after a streaming
  // re-render that wiped innerHTML. Stored on the element
  // itself (not a child) so the cache survives the reset.
  bubbleEl._rawText = text;
  bubbleEl.innerHTML = markdownToHtml(text);
  decorateSafeLinks(bubbleEl);
  decorateCodeBlocks(bubbleEl);
  renderMathInDom(bubbleEl);
  if (bubbleEl._replayBtn || bubbleEl.classList.contains("chat-message--markdown")) {
    ensureReplayButton(bubbleEl);
    refreshReplayButtonVisibility();
  }
  if (bubbleEl._copyBtn && bubbleEl.classList.contains("chat-assistant")) {
    ensureCopyButton(bubbleEl, "assistant");
  }
  if (bubbleEl._editBtn && bubbleEl.classList.contains("chat-user")) {
    ensureEditPencil(bubbleEl, "user");
  }
  if (bubbleEl._regenBtn) {
    ensureRegenerateButton(bubbleEl);
  }
  if (bubbleEl._forkBtn && bubbleEl.classList.contains("chat-assistant")) {
    ensureForkButton(bubbleEl);
  }
  if (bubbleEl._toolsFooterEl) {
    const replayBtn = bubbleEl._replayBtn;
    if (replayBtn) {
      bubbleEl.insertBefore(bubbleEl._toolsFooterEl, replayBtn);
    } else {
      bubbleEl.appendChild(bubbleEl._toolsFooterEl);
    }
  }
  if (bubbleEl._weatherCards && bubbleEl._weatherCards.length > 0) {
    const replayBtn = bubbleEl._replayBtn;
    for (const card of bubbleEl._weatherCards) {
      bubbleEl.insertBefore(card, replayBtn);
    }
  }
  if (bubbleEl._approvalCards && bubbleEl._approvalCards.length > 0) {
    const replayBtn = bubbleEl._replayBtn;
    for (const card of bubbleEl._approvalCards) {
      bubbleEl.insertBefore(card, replayBtn);
    }
  }
  if (
    bubbleEl.classList.contains("chat-message--tool-pending")
    && bubbleEl._toolLoadingEl
  ) {
    bubbleEl.appendChild(bubbleEl._toolLoadingEl);
  }
  if (bubbleEl._reasoningEl) {
    bubbleEl.insertBefore(bubbleEl._reasoningEl, bubbleEl.firstChild);
  }
}

export function ensureReplayButton(bubbleEl) {
  let btn = bubbleEl._replayBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-replay";
  btn.setAttribute("aria-label", "Replay this message aloud");
  btn.title = "Replay this message aloud";
  btn.hidden = false;
  btn.innerHTML = `
    <svg class="chat-message-replay-icon-idle" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77 0-4.28-2.99-7.86-7-8.77z" fill="currentColor"/>
    </svg>
    <svg class="chat-message-replay-icon-playing" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", () => replayMessage(bubbleEl, btn));
  bubbleEl.appendChild(btn);
  bubbleEl._replayBtn = btn;
  return btn;
}

export function ensureCopyButton(bubbleEl, role) {
  let btn = bubbleEl._copyBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-copy";
  const isAssistant = role === "assistant";
  btn.setAttribute(
    "aria-label",
    isAssistant ? "Copy as Markdown" : "Copy message text"
  );
  btn.title = isAssistant ? "Copy as Markdown" : "Copy message text";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    copyBubbleToClipboard(bubbleEl, isAssistant);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._copyBtn = btn;
  return btn;
}

async function copyBubbleToClipboard(bubbleEl, asMarkdown) {
  const raw = (bubbleEl._rawText ?? "").toString();
  const payload = asMarkdown
    ? raw
    : (raw || (bubbleEl.textContent || ""));
  if (!payload) return;
  let ok = true;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(payload);
    } else {
      const ta = document.createElement("textarea");
      ta.value = payload;
      ta.setAttribute("readonly", "");
      ta.style.position = "absolute";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      ta.select();
      ok = document.execCommand("copy");
      document.body.removeChild(ta);
    }
  } catch (e) {
    console.warn("chat.js: clipboard write failed", e);
    ok = false;
  }
  flashCopyFeedback(bubbleEl, ok);
}

function flashCopyFeedback(bubbleEl, ok) {
  const btn = bubbleEl._copyBtn;
  if (!btn) return;
  if (btn._copyFlashTimer) {
    clearTimeout(btn._copyFlashTimer);
  }
  const checkPath = "M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";
  const crossPath = "M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z";
  const origPath = "M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z";
  const path = btn.querySelector("svg path");
  if (path) path.setAttribute("d", ok ? checkPath : crossPath);
  btn.classList.add(ok
    ? "chat-message-copy--flash-ok"
    : "chat-message-copy--flash-fail");
  btn.setAttribute("aria-label", ok ? "Copied" : "Copy failed");
  btn.setAttribute("title", ok ? "Copied" : "Copy failed");
  btn._copyFlashTimer = setTimeout(() => {
    if (path) path.setAttribute("d", origPath);
    btn.classList.remove(
      "chat-message-copy--flash-ok",
      "chat-message-copy--flash-fail",
    );
    const isAssistant = bubbleEl.classList.contains("chat-assistant");
    btn.setAttribute(
      "aria-label",
      isAssistant ? "Copy as Markdown" : "Copy message text",
    );
    btn.setAttribute(
      "title",
      isAssistant ? "Copy as Markdown" : "Copy message text",
    );
    btn._copyFlashTimer = null;
  }, 1400);
}

export function ensureEditPencil(bubbleEl, role) {
  if (role !== "user") return null;
  let btn = bubbleEl._editBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-edit-pencil";
  btn.setAttribute("aria-label", "Edit this message");
  btn.title = "Edit this message";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25zM20.71 7.04c.39-.39.39-1.02 0-1.41l-2.34-2.34a.9959.9959 0 0 0-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    startEditUserBubble(bubbleEl, btn);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._editBtn = btn;
  return btn;
}

export function ensureRegenerateButton(bubbleEl) {
  let btn = bubbleEl._regenBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-regenerate";
  btn.setAttribute("aria-label", "Regenerate the last reply");
  btn.title = "Regenerate the last reply";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    regenerateLastAssistant();
  });
  bubbleEl.appendChild(btn);
  bubbleEl._regenBtn = btn;
  return btn;
}

export function refreshRegenerateButtonVisibility() {
  const all = messagesEl.querySelectorAll(".chat-assistant");
  const last = all[all.length - 1];
  messagesEl.querySelectorAll(".chat-message-regenerate").forEach((btn) => {
    const bubble = btn.closest(".chat-assistant");
    if (bubble !== last) {
      btn.remove();
    }
  });
  if (last && !last.classList.contains("chat-message--streaming")
      && !last.classList.contains("chat-message--widget-only")) {
    ensureRegenerateButton(last);
  }
}

export function ensureForkButton(bubbleEl) {
  let btn = bubbleEl._forkBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-fork";
  btn.setAttribute("aria-label", "Fork the conversation from this message");
  btn.title = "Fork from here";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"
         fill="none" stroke="currentColor" stroke-width="2"
         stroke-linecap="round" stroke-linejoin="round">
      <line x1="6" y1="3" x2="6" y2="15"/>
      <circle cx="18" cy="6" r="3"/>
      <circle cx="6" cy="18" r="3"/>
      <path d="M18 9a9 9 0 0 1-9 9"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    forkFromBubble(bubbleEl);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._forkBtn = btn;
  return btn;
}

async function forkFromBubble(bubbleEl) {
  const sid = activeSessionId();
  const messageId = bubbleEl.dataset.messageId;
  const history = loadHistory(sid);
  const prefix = computeForkPrefix(history, messageId);
  if (prefix.length === 0) return;
  const parent = loadSessions().find((s) => s.id === sid);
  const baseTitle = (parent && parent.title) || DEFAULT_TITLE;
  const session = createSessionObj(`${baseTitle} (fork)`.slice(0, TITLE_MAX));
  saveHistory(session.id, prefix);
  persistNewSession(session);
  let forkedServerId = null;
  if (chatMessagesEnabled() && messageId) {
    try {
      const serverSid = await getServerSessionId();
      const resp = await fetch(`/v1/chat/session/${serverSid}/fork`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: JSON.stringify({ up_to_message_id: messageId }),
      });
      if (resp.ok) {
        const body = await resp.json();
        if (body && typeof body.id === "string") {
          forkedServerId = body.id;
          markMigrated(session.id);
          const listResp = await fetch(`/v1/chat/session/${forkedServerId}/messages`);
          if (listResp.ok) {
            const rows = (await listResp.json()).data || [];
            if (rows.length === prefix.length) {
              for (let i = 0; i < rows.length; i += 1) {
                prefix[i].id = rows[i].id;
                prefix[i].version = rows[i].version;
              }
              saveHistory(session.id, prefix);
            }
          }
        }
      }
    } catch (e) {
      console.warn("chat.js: server fork failed, keeping local-only fork", e);
    }
  }
  if (forkedServerId) adoptServerSessionId(forkedServerId);
  switchToSession(session.id);
}

export function startEditUserBubble(bubbleEl, btn) {
  const messageId = bubbleEl.dataset.messageId;
  if (!messageId) return;
  // Hide the pencil + copy button while the form is open so a
  // second click on the pencil cannot double-insert a form.
  btn.hidden = true;
  if (bubbleEl._copyBtn) bubbleEl._copyBtn.hidden = true;
  const text = (bubbleEl._rawText != null)
    ? bubbleEl._rawText
    : (bubbleEl.textContent || "");
  const rec = findViewMessage(messageId);
  const chips = bubbleEl.querySelector(".chat-message-attachments");
  const form = document.createElement("form");
  form.className = "chat-message-edit-form";
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.rows = Math.min(8, Math.max(1, text.split("\n").length));
  ta.setAttribute("aria-label", "Edited message");
  form.appendChild(ta);
  const hint = document.createElement("span");
  hint.className = "chat-message-edit-form-hint";
  hint.setAttribute("aria-hidden", "true");
  hint.textContent = "Enter to save · Shift+Enter for newline · Esc to cancel";
  form.appendChild(hint);
  const actions = document.createElement("div");
  actions.className = "chat-message-edit-form-actions";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "chat-message-edit-btn";
  cancel.textContent = "Cancel";
  cancel.addEventListener("click", () => cancelEdit(bubbleEl));
  const save = document.createElement("button");
  save.type = "submit";
  save.className = "chat-message-edit-btn chat-message-edit-btn--primary";
  save.textContent = "Save & resubmit";
  const refreshSaveState = () => {
    save.disabled = ta.value.trim().length === 0;
  };
  save.disabled = ta.value.trim().length === 0;
  actions.appendChild(cancel);
  actions.appendChild(save);
  form.appendChild(actions);
  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    if (save.disabled) return;
    commitEdit(bubbleEl, ta.value, btn);
  });
  ta.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") {
      ev.preventDefault();
      cancelEdit(bubbleEl);
      return;
    }
    if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing) {
      ev.preventDefault();
      if (!save.disabled) {
        commitEdit(bubbleEl, ta.value, btn);
      }
    }
  });
  ta.addEventListener("input", () => {
    autosizeTextarea(ta);
    refreshSaveState();
  });
  // The bubble's content node is owned by the v-for (`v-if="m.editing"`
  // swaps it for an empty host div); flip the flag and let the view
  // create the host, then move the form into it so Vue never has to
  // patch around an imperatively-removed text node.
  if (rec) rec.editing = true;
  nextTick(() => {
    const host = bubbleEl.querySelector(":scope > .chat-message__edit-host");
    if (host) host.appendChild(form);
    else bubbleEl.insertBefore(form, chips || null);
    bubbleEl._editForm = form;
    bubbleEl._editSaveBtn = save;
    ta.focus();
    autosizeTextarea(ta);
  });
}

function autosizeTextarea(ta) {
  ta.style.height = "auto";
  ta.style.height = `${Math.min(ta.scrollHeight, 320)}px`;
}

export function cancelEdit(bubbleEl) {
  const sessionId = bubbleEl.dataset.sessionId;
  const messageId = bubbleEl.dataset.messageId;
  if (!sessionId || !messageId) return;
  const rec = findViewMessage(messageId);
  if (rec) rec.editing = false;
  if (bubbleEl._editForm && bubbleEl._editForm.isConnected) bubbleEl._editForm.remove();
  bubbleEl._editForm = null;
  if (bubbleEl._editBtn) bubbleEl._editBtn.hidden = false;
  if (bubbleEl._copyBtn) bubbleEl._copyBtn.hidden = false;
  // Re-read the persisted record so the cancel path shows whatever
  // is on disk (an edit committed from another tab shows up here).
  const h = loadHistory(sessionId);
  const histRec = h.find((m) => m.id === messageId);
  if (!histRec) {
    if (rec) {
      const idx = store.chat.messages.indexOf(rec);
      if (idx !== -1) store.chat.messages.splice(idx, 1);
    }
    return;
  }
  if (rec && rec.content !== histRec.content) rec.content = histRec.content;
}

export async function commitEdit(bubbleEl, newText, btn) {
  const sessionId = bubbleEl.dataset.sessionId;
  const messageId = bubbleEl.dataset.messageId;
  if (!sessionId || !messageId) return;
  const trimmed = (newText || "").trim();
  if (!trimmed) return;
  // Optimistic-concurrency: read the version from the bubble
  // (set by the view from the record, or by the server response on
  // first write).
  const version = parseInt(bubbleEl.dataset.version || "1", 10);
  const h = loadHistory(sessionId);
  const idx = h.findIndex((m) => m.id === messageId);
  if (idx === -1) return;
  try {
    const updated = await editMessageOnServer(
      sessionId, messageId, trimmed, version,
    );
    // Truncate the local history past the edited message so
    // the rendered list matches the server (the server keeps
    // the slice up to `idx + 1` as well; the next LLM turn
    // will see a clean state).
    h[idx].content = updated.content;
    h[idx].version = updated.version;
    const truncated = h.slice(0, idx + 1);
    saveHistory(sessionId, truncated);
    renderHistory(sessionId);
    enqueueTurn(() => streamReply(sessionId, trimmed));
  } catch (e) {
    if (e && e.status === 409) {
      showEditConflict(bubbleEl);
      return;
    }
    if (e && e.status === 403) {
      showEditForbidden(bubbleEl);
      return;
    }
    if (e && e.status === 404) {
      showEditMissing(bubbleEl);
      return;
    }
    console.warn("chat.js: edit message failed", e);
    showEditGenericError(bubbleEl, e?.message || String(e));
  }
}

function showEditConflict(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "This message changed on the server — reload to see the latest.",
  );
}

function showEditForbidden(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "You do not have permission to edit this message.",
  );
}

function showEditMissing(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "This message no longer exists on the server.",
  );
}

function showEditGenericError(bubbleEl, msg) {
  showEditInlineError(bubbleEl, `Edit failed: ${msg}`);
}

function showEditInlineError(bubbleEl, msg) {
  const form = bubbleEl._editForm;
  if (!form) {
    console.warn("chat.js: cannot show edit error — form is gone", msg);
    return;
  }
  let err = form.querySelector(".chat-message-edit-error");
  if (!err) {
    err = document.createElement("p");
    err.className = "chat-message-edit-error";
    form.appendChild(err);
  }
  err.textContent = msg;
}

async function regenerateLastAssistant() {
  const sid = activeSessionId();
  if (!sid) return;
  const inf = chatRuntime.inflight;
  if (inf) {
    inf.controller.abort();
    await new Promise((r) => setTimeout(r, 0));
  }
  // Drop the last assistant from local history FIRST so the
  // user sees immediate visual feedback AND the upcoming
  // `streamReply` (which bails when the last history entry is
  // not a user turn) sees a clean tail.
  const h = loadHistory(sid);
  let removedAny = false;
  for (let i = h.length - 1; i >= 0; i--) {
    if (h[i].role === "user") {
      if (i < h.length - 1) {
        h.length = i + 1;
        removedAny = true;
      }
      break;
    }
  }
  if (removedAny) {
    saveHistory(sid, h);
    renderHistory(sid);
    refreshExportMenuVisibility(activeSessionId());
  }
  const serverSid = await getServerSessionId();
  try {
    const resp = await fetch(`/v1/chat/session/${serverSid}/regenerate`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
    });
    if (!resp.ok && resp.status !== 204) {
      const body = await resp.text().catch(() => "");
      throw new Error(`regenerate failed: HTTP ${resp.status} ${body}`);
    }
  } catch (e) {
    // Non-fatal: the local delete above already cleared the
    // bubble, and the next streamReply will POST a fresh
    // assistant turn so the table stays consistent.
    console.warn("chat.js: regenerate HTTP failed; local delete already applied", e);
  }
  for (let i = h.length - 1; i >= 0; i--) {
    if (h[i].role === "user") {
      const userText = h[i].content;
      enqueueTurn(() => streamReply(sid, userText));
      return;
    }
  }
}

// Schedule a markdown re-render of `bubbleEl` for the next animation
// frame. If a render is already pending, the call is a no-op — the
// pending render will use the latest `accumulated` text by closure.
export function scheduleMarkdownRender(bubbleEl, getText) {
  if (bubbleEl.dataset.mdPending === "1") return;
  bubbleEl.dataset.mdPending = "1";
  requestAnimationFrame(() => {
    bubbleEl.dataset.mdPending = "0";
    applyMarkdown(bubbleEl, getText());
  });
}

// ---- Store-driven message list ---------------------------------------------
//
// 6c-2: `appendBubble` no longer appends DOM — it builds a view record
// and pushes it into `store.chat.messages` (the keyed v-for source of
// truth); `chat-messages-view.js` renders it and calls `syncMessagesDom`
// to attach the imperative decorations. The streaming assistant reply
// is the exception: `beginStream` parks it in `store.chat.streaming`
// (the imperative island) so per-token renders never re-patch the list.

export function beginStream(sessionId, model) {
  const id = mintMessageId();
  setStreaming({ id, sessionId, model });
  return id;
}

export async function streamElFor() {
  await nextTick();
  return window.__nagentChatMessages?.streamEl?.() || null;
}

export function appendBubble(role, text, {
  persist = true, model = null, markdown = false, sessionId = null,
  attachments = null, messageId = null, version = null, linkPreview = null,
  reasoning = null,
} = {}) {
  const sid = sessionId ?? (persist ? activeSessionId() : null);
  if (persist && !sid) {
    console.warn("appendBubble called without a sessionId; skipping persist");
    return null;
  }
  const id = messageId || mintMessageId();
  const record = {
    id,
    role,
    content: text,
    ts: Date.now(),
    model,
    version: version ?? 1,
    sessionId: sid,
    markdown: markdown === true,
    attachments: attachments?.length ? attachments : undefined,
    linkPreview: linkPreview || undefined,
    reasoning: reasoning || undefined,
  };
  pushViewMessage(record);
  if (persist) {
    const history = loadHistory(sid);
    history.push({
      id,
      role,
      content: text,
      ts: Date.now(),
      model,
      version: version ?? 1,
      attachments: attachments?.length ? attachments : undefined,
      linkPreview: linkPreview || undefined,
    });
    saveHistory(sid, history);
    if (role === "user") {
      const userCount = history.filter((m) => m.role === "user").length;
      if (userCount === 1) {
        renameSession(sid, deriveTitle(text));
      } else {
        touchSession(sid);
      }
    } else {
      touchSession(sid);
    }
    renderSessionList();
    refreshExportMenuVisibility(activeSessionId());
    // Fire-and-forget mirror to the server (the localStorage
    // copy stays the source of truth until the round-trip
    // returns; a transient failure is retried on the next
    // page load via the migration shim).
    appendMessageToServer(sid, {
      id, role, content: text, model,
    }).then((assignedId) => {
      if (assignedId && assignedId !== id) {
        // Server minted a different id: update the store record +
        // the history row so the next read uses the server id.
        const rec = findViewMessage(id);
        if (rec) rec.id = assignedId;
        const h = loadHistory(sid);
        const idx = h.findIndex((m) => m.id === id);
        if (idx !== -1) {
          h[idx].id = assignedId;
          saveHistory(sid, h);
        }
        bumpRev();
      }
    }).catch((e) => {
      console.warn("chat.js: appendMessageToServer failed", e);
    });
  }
  return record;
}

export function appendError(text) {
  pushViewMessage({
    id: mintMessageId(),
    role: "error",
    content: `[error] ${text}`,
    sessionId: store.chat.sessionId || null,
    ephemeral: true,
  });
  scrollMessagesToBottom();
}

// Load a session's history into the store. The view's watcher fires on
// the `rev` bump and runs `syncMessagesDom`, so this function itself
// only owns the data swap (plus the export-menu affordance, which does
// not need the bubble DOM).
export function renderHistory(sessionId) {
  loadSessionIntoStore(sessionId);
  refreshExportMenuVisibility(activeSessionId() || sessionId);
}

// Idempotent post-render pass wired as `window.__nagentChatMessages.onSync`
// by chat.js: walks the store list, finds each bubble element by
// `data-message-id`, and (re)attaches the imperative decorations —
// action buttons, reasoning pill, attachment chips, link preview, and
// the tool entries / approval cards / widgets hanging off assistant
// bubbles. `ensure*` helpers no-op when their button is already
// connected, and tool entries dedup by `data-tool-id`, so re-running
// after every render is safe.
export function syncMessagesDom() {
  const host = document.getElementById("chat-messages");
  if (!host) return;
  const msgs = store.chat.messages;
  let toolAnchorEl = null;
  for (const m of msgs) {
    if (m.role === "tool") {
      if (toolAnchorEl) {
        const id = m.tool_call_id || "";
        const name = m.name || "tool";
        const existing = id
          ? host.querySelector(
              `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"], ` +
              `details.chat-message__tool-usage[data-tool-id="${CSS.escape(id)}"]`,
            )
          : null;
        if (!existing) {
          appendToolBubble(
            null,
            { id, name, args: null, index: 0 },
            toolAnchorEl,
          );
        }
        const summary = m.summary
          || (m.content ? truncateSummary(m.content) : "");
        resolveToolBubble(null, {
          id,
          name,
          ok: !m.needs_approval,
          summary,
          content: m.content,
          needs_approval: m.needs_approval === true,
          prompt: m.prompt || null,
          decision: m.decision || null,
        });
      }
      continue;
    }
    const el = bubbleElFor(m.id);
    if (!el) continue;
    el._rawText = m.content || "";
    if (m.role === "assistant") {
      attachReasoning(el, m.reasoning || null);
      ensureReplayButton(el);
      ensureForkButton(el);
      ensureCopyButton(el, "assistant");
      if (Array.isArray(m.tool_calls) && m.tool_calls.length > 0) {
        toolAnchorEl = el;
        for (const tc of m.tool_calls) {
          let args = {};
          try { args = JSON.parse(tc.function?.arguments || "{}"); }
          catch (_e) { args = {}; }
          const tcId = tc.id || "";
          const existing = tcId
            ? el.querySelector(
                `details.chat-message__tool-entry[data-tool-id="${CSS.escape(tcId)}"]`,
              )
            : null;
          if (!existing) {
            appendToolBubble(
              null,
              { id: tc.id, name: tc.function?.name || "tool", args, index: 0 },
              el,
            );
          }
        }
      } else {
        toolAnchorEl = el;
      }
    } else {
      if (m.attachments?.length) {
        let tray = el.querySelector(":scope > .chat-message-attachments");
        if (!tray) {
          tray = document.createElement("ul");
          tray.className = "chat-message-attachments";
          el.appendChild(tray);
        }
        window.__nagentAttachments?.renderChips(tray, m.attachments);
      }
      if (m.linkPreview && m.role === "user") {
        renderLinkPreviewCard(el, m.linkPreview);
      }
      ensureEditPencil(el, m.role);
      toolAnchorEl = null;
    }
  }
  // Historical assistant bubbles: collapse the inlined tools footer
  // by default so the rehydrated view matches the "retracted after
  // the reply settles" rule. Live streams collapse the same footer
  // in `streamReply`'s `finally` block.
  for (const bubble of host.querySelectorAll(".chat-assistant")) {
    const footer = bubble.querySelector(".chat-message__tools-summary");
    if (footer) footer.open = false;
  }
  rehydratePausedState(msgs);
  refreshRegenerateButtonVisibility();
}

function attachReasoning(bubbleEl, reasoning) {
  if (!reasoning) return;
  let details = bubbleEl._reasoningEl;
  if (details && details.isConnected) {
    const pre = details.querySelector(".chat-message__reasoning-body");
    if (pre) pre.textContent = reasoning;
    return;
  }
  details = document.createElement("details");
  details.className = "chat-message__reasoning";
  const summary = document.createElement("summary");
  summary.textContent = "Reasoning";
  details.appendChild(summary);
  const pre = document.createElement("pre");
  pre.className = "chat-message__reasoning-body";
  pre.textContent = reasoning;
  details.appendChild(pre);
  bubbleEl._reasoningEl = details;
  bubbleEl.insertBefore(details, bubbleEl.firstChild);
}

export async function renderModelNotFoundIfApplicable(assistantEl, err) {
  const body = extractErrorBodyJson(err);
  if (!body) return false;
  const errorObj = body.error;
  if (!errorObj || errorObj.type !== "model_not_found") return false;
  const requested = errorObj.param || "";
  const upstreamMessage = errorObj.message || "model not found";
  const available = Array.isArray(errorObj.available) ? errorObj.available : [];
  const sessionId = assistantEl?.dataset?.sessionId || activeSessionId();

  assistantEl.classList.remove("chat-message--streaming");
  assistantEl.innerHTML = "";

  const wrap = document.createElement("div");
  wrap.className = "chat-model-not-found";
  const heading = document.createElement("p");
  heading.className = "chat-model-not-found-heading";
  heading.textContent = requested
    ? `Model “${requested}” is not available on the upstream.`
    : `Model not available on the upstream.`;
  wrap.appendChild(heading);
  const detail = document.createElement("p");
  detail.className = "chat-model-not-found-detail";
  detail.textContent = upstreamMessage;
  wrap.appendChild(detail);

  if (available.length > 0) {
    const list = document.createElement("div");
    list.className = "chat-model-not-found-list";
    list.setAttribute("role", "group");
    list.setAttribute("aria-label", "Available models");
    for (const id of available) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chat-model-not-found-pick";
      btn.textContent = id;
      btn.dataset.modelId = id;
      btn.addEventListener("click", () =>
        pickModelAndRetry(btn, sessionId, requested),
      );
      list.appendChild(btn);
    }
    wrap.appendChild(list);
    const hint = document.createElement("p");
    hint.className = "chat-model-not-found-hint";
    hint.textContent =
      "Pick a model to swap the dropdown and re-send the last turn.";
    wrap.appendChild(hint);
  } else {
    const hint = document.createElement("p");
    hint.className = "chat-model-not-found-hint";
    if (nagentFeatures.llm_provider && nagentFeatures.llm_provider !== "ollama") {
      hint.textContent =
        "Pick another model in the dropdown, then re-send the last turn. " +
        "Or set `LLM_MODEL` / `[llm].default_model` on this server.";
    } else {
      hint.textContent =
        "Run `ollama pull <name>` on the upstream, then re-send. " +
        "Or set `OLLAMA_MODEL` / `[llm].default_model` on this server.";
    }
    wrap.appendChild(hint);
  }

  assistantEl.appendChild(wrap);
  return true;
}

async function pickModelAndRetry(buttonEl, sessionId, requestedModelId) {
  const newId = buttonEl.dataset.modelId;
  if (!newId) return;
  if (Array.from(modelEl.options).some((o) => o.value === newId)) {
    modelEl.value = newId;
  } else {
    const opt = document.createElement("option");
    opt.value = newId;
    opt.textContent = newId;
    modelEl.appendChild(opt);
    modelEl.value = newId;
  }
  saveSelectedModel(modelEl.value);
  syncModelButton();
  const picker = buttonEl.closest(".chat-model-not-found");
  if (picker) {
    picker
      .querySelectorAll("button.chat-model-not-found-pick")
      .forEach((b) => {
        b.disabled = true;
      });
    buttonEl.classList.add("chat-model-not-found-pick--loading");
    buttonEl.textContent = `${newId}…`;
  }
  const history = loadHistory(sessionId);
  const lastUserIdx = (() => {
    for (let i = history.length - 1; i >= 0; i--) {
      if (history[i]?.role === "user") return i;
    }
    return -1;
  })();
  if (lastUserIdx < 0) return;
  const userText = history[lastUserIdx].content || "";
  // Drop the picker bubble — its content was diagnostic only. When
  // it is the streaming island, clear the island through the store.
  const bubble = buttonEl.closest(".chat-message");
  if (bubble && bubble === window.__nagentChatMessages?.streamEl?.()) {
    setStreaming(null);
  } else if (bubble && bubble.parentElement === document.getElementById("chat-messages")) {
    bubble.remove();
  }
  await streamReply(sessionId, userText);
}

// The Discussion-mode voice oscilloscope (§4.10) lives as a direct
// child of `#chat-messages`; the Vue view captures the element before
// mount and re-pins it to the end after every render, so this helper
// only matters for imperative appends outside the v-for.
export function ensureInlineVoiceGraphAtEnd() {
  const host = document.getElementById("chat-messages");
  if (!host) return;
  for (const child of host.children) {
    if (child.classList?.contains("voice-graph--inline")) {
      host.appendChild(child);
      return;
    }
  }
}

export function renderLinkPreviewCard(bubbleEl, preview) {
  if (!preview || bubbleEl.querySelector(":scope > .link-preview-card")) return;
  const url = safeHttpsUrl(preview.final_url || preview.url);
  if (!url) return;
  const card = document.createElement("a");
  card.className = "link-preview-card";
  card.href = url;
  card.target = "_blank";
  card.rel = "noopener noreferrer";
  const site = document.createElement("span");
  site.className = "link-preview-site";
  site.textContent = preview.site_name || safeHostOf(url);
  const title = document.createElement("span");
  title.className = "link-preview-title";
  title.textContent = preview.title || url;
  card.append(site, title);
  if (preview.description) {
    const desc = document.createElement("span");
    desc.className = "link-preview-desc";
    desc.textContent = preview.description;
    card.appendChild(desc);
  }
  bubbleEl.appendChild(card);
}

export async function maybeFetchLinkPreview(sessionId, messageId, text) {
  const agentNames = window.__nagentFeatures?.agent_names;
  if (!Array.isArray(agentNames) || !agentNames.includes("link_preview")) return;
  const url = detectFirstUrl(text);
  if (!url) return;
  let preview = null;
  try {
    const resp = await fetch("/v1/agents/link_preview/invoke", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
      body: JSON.stringify({ arguments: { url } }),
    });
    if (!resp.ok) return;
    const body = await resp.json();
    if (body && typeof body.result === "string") {
      try {
        preview = JSON.parse(body.result);
      } catch (_e) {
        return;
      }
    }
  } catch (_e) {
    return;
  }
  if (!preview || typeof preview !== "object") return;
  if (!preview.title && !preview.description && !preview.site_name) return;
  await nextTick();
  const bubbleEl = bubbleElFor(messageId);
  if (!bubbleEl) return;
  bubbleEl._linkPreview = preview;
  renderLinkPreviewCard(bubbleEl, preview);
  const history = loadHistory(sessionId);
  const idx = history.findIndex((m) => m.id === messageId);
  if (idx !== -1) {
    history[idx].linkPreview = preview;
    saveHistory(sessionId, history);
    const rec = findViewMessage(messageId);
    if (rec) rec.linkPreview = preview;
  }
}
