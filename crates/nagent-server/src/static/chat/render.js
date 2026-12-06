import { nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store, chatRuntime } from "/static/store.js";
import {
  mintMessageId,
  pushViewMessage,
  loadSessionIntoStore,
  reloadActiveSessionIntoStore,
  findViewMessage,
  setStreaming,
  bumpRev,
  scrollMessagesToBottom,
} from "/static/chat/messages.js";
import { $ } from "/static/chat/dom.js";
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
import { syncModelButton } from "/static/chat-model-combo.js";
import { nagentFeatures } from "/static/chat/features.js";
import { computeForkPrefix } from "/static/chat-fork-core.js";
import { refreshReplayButtonVisibility } from "/static/chat/tts.js";
import {
  detectFirstUrl,
  extractErrorBodyJson,
} from "/static/chat/text.js";
import {
  markdownToHtml,
  decorateSafeLinks,
  renderMathInDom,
} from "/static/vue-components.js";

// Render cluster (6c-2/6c-3): the markdown pipeline for the streaming
// island, the record-driven bubble actions (copy / edit / fork /
// regenerate — routed from the view's CustomEvents by chat.js), and the
// store-driven message list (`appendBubble` pushes a record into
// `store.chat.messages`; `chat-messages-view.js` renders the keyed v-for
// composed of sub-components). Cross-module calls go through
// `chatRuntime.deps` (wired by chat.js).

const replayMessage = (...a) => chatRuntime.deps.replayMessage(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const enqueueTurn = (...a) => chatRuntime.deps.enqueueTurn(...a);
const streamReply = (...a) => chatRuntime.deps.streamReply(...a);
const switchToSession = (...a) => chatRuntime.deps.switchToSession(...a);
const renderSessionList = (...a) => chatRuntime.deps.renderSessionList(...a);

const modelEl = () => $("chat-model");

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

// 6c-3: bubble actions are record-driven — the messages view dispatches
// `nagent:message-action` / `nagent:message-edit` CustomEvents (one
// delegated click listener on the host) and chat.js routes them here.
// No DOM expandos, no per-bubble listeners on committed bubbles.

export function copyMessageById(messageId) {
  const rec = findViewMessage(messageId);
  if (!rec) return false;
  const raw = (rec.content ?? "").toString();
  const payload = rec.role === "assistant" ? raw : (raw || "");
  if (!payload) return false;
  return writeClipboardText(payload);
}

async function writeClipboardText(text) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "absolute";
    ta.style.left = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch (e) {
    console.warn("chat.js: clipboard write failed", e);
    return false;
  }
}

export function startEditById(messageId) {
  const rec = findViewMessage(messageId);
  if (!rec || rec.role !== "user") return;
  rec.editError = "";
  rec.editing = true;
}

export function cancelEditById(messageId) {
  const rec = findViewMessage(messageId);
  if (!rec) return;
  rec.editing = false;
  rec.editError = "";
  // Re-read the persisted record so the cancel path shows whatever is
  // on disk (an edit committed from another tab shows up here).
  const sid = rec.sessionId || store.chat.sessionId;
  const h = loadHistory(sid);
  const histRec = h.find((m) => m.id === messageId);
  if (!histRec) {
    const idx = store.chat.messages.indexOf(rec);
    if (idx !== -1) store.chat.messages.splice(idx, 1);
    return;
  }
  if (rec.content !== histRec.content) rec.content = histRec.content;
}

export async function commitEditById(messageId, newText) {
  const rec = findViewMessage(messageId);
  if (!rec) return;
  const sessionId = rec.sessionId || store.chat.sessionId;
  if (!sessionId || !messageId) return;
  const trimmed = (newText || "").trim();
  if (!trimmed) return;
  const version = parseInt(rec.version != null ? String(rec.version) : "1", 10) || 1;
  const h = loadHistory(sessionId);
  const idx = h.findIndex((m) => m.id === messageId);
  if (idx === -1) return;
  try {
    const updated = await editMessageOnServer(sessionId, messageId, trimmed, version);
    h[idx].content = updated.content;
    h[idx].version = updated.version;
    const truncated = h.slice(0, idx + 1);
    saveHistory(sessionId, truncated);
    // The await above can resolve after the user switched to another
    // session — only re-render / re-queue when this session is still
    // the one on screen, otherwise the old session's bubbles would
    // bleed into the new chat's pane.
    if (store.chat.sessionId === sessionId) {
      reloadActiveSessionIntoStore(sessionId);
      enqueueTurn(() => streamReply(sessionId, trimmed));
    }
  } catch (e) {
    if (e && e.status === 409) {
      rec.editError = "This message changed on the server — reload to see the latest.";
    } else if (e && e.status === 403) {
      rec.editError = "You do not have permission to edit this message.";
    } else if (e && e.status === 404) {
      rec.editError = "This message no longer exists on the server.";
    } else {
      console.warn("chat.js: edit message failed", e);
      rec.editError = `Edit failed: ${e?.message || String(e)}`;
    }
  }
}

export async function forkFromMessage(messageId) {
  const sid = activeSessionId();
  if (!sid || !messageId) return;
  const history = loadHistory(sid);
  const prefix = computeForkPrefix(history, messageId);
  if (prefix.length === 0) return;
  const parent = loadSessions().find((s) => s.id === sid);
  const baseTitle = (parent && parent.title) || DEFAULT_TITLE;
  const session = createSessionObj(`${baseTitle} (fork)`.slice(0, TITLE_MAX));
  saveHistory(session.id, prefix);
  persistNewSession(session);
  let forkedServerId = null;
  if (chatMessagesEnabled()) {
    try {
      const serverSid = await getServerSessionId();
      const resp = await fetch(`/v1/chat/session/${serverSid}/fork`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...window.nagentAuth?.csrfHeaders() },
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

export async function regenerateLastAssistant() {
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
// 6c-2/6c-3: `appendBubble` no longer appends DOM — it builds a view
// record and pushes it into `store.chat.messages` (the keyed v-for
// source of truth); `chat-messages-view.js` renders it as a composition
// of bubble sub-components. The streaming assistant reply is the
// exception: `beginStream` parks it in `store.chat.streaming` (the
// imperative island) so per-token renders never re-patch the list.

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
// the `rev` bump; the keyed v-for re-renders the bubbles from the
// records, so this function itself only owns the data swap (plus the
// export-menu affordance, which does not need the bubble DOM).
export function renderHistory(sessionId) {
  loadSessionIntoStore(sessionId);
  refreshExportMenuVisibility(activeSessionId() || sessionId);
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
  if (Array.from(modelEl().options).some((o) => o.value === newId)) {
    modelEl().value = newId;
  } else {
    const opt = document.createElement("option");
    opt.value = newId;
    opt.textContent = newId;
    modelEl().appendChild(opt);
    modelEl().value = newId;
  }
  saveSelectedModel(modelEl().value);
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
  } else if (bubble) {
    // Committed bubbles are vdom-owned — never remove() them (detaching a
    // Vue node crashes the next patch); splice the record from the store.
    const mid = bubble.getAttribute("data-message-id");
    const rec = mid ? findViewMessage(mid) : null;
    if (rec) {
      const idx = store.chat.messages.indexOf(rec);
      if (idx !== -1) store.chat.messages.splice(idx, 1);
    }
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
  // The view renders the card from `rec.linkPreview` — no DOM writes.
  const history = loadHistory(sessionId);
  const idx = history.findIndex((m) => m.id === messageId);
  if (idx !== -1) {
    history[idx].linkPreview = preview;
    saveHistory(sessionId, history);
  }
  const rec = findViewMessage(messageId);
  if (rec) {
    rec.linkPreview = preview;
    bumpRev();
  }
}
