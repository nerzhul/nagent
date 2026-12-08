import { store, chatRuntime } from "/static/store.js";
import {
  scrollMessagesToBottom,
  setStreaming,
  reloadActiveSessionIntoStore,
  mintMessageId,
  findViewMessage,
  bumpRev,
} from "/static/chat/messages.js";
import { $ } from "/static/chat/dom.js";
import {
  loadHistory,
  saveHistory,
  touchSession,
} from "/static/chat-sessions.js";
import { getServerSessionId } from "/static/chat/server-session.js";
import { appendMessageToServer } from "/static/chat/server-sync.js";
import { refreshExportMenuVisibility } from "/static/chat/session-export.js";
import { toWireMessages } from "/static/chat-fork-core.js";
import { getTtsSettings, sanitizeForTts } from "/static/chat/tts.js";
import { createLiveReasoningBlock } from "/static/chat/reasoning.js";
import { currentSandboxIdForSend } from "/static/sandboxes-view.js";

// Stream cluster (6c-2): the SSE reply loop, the turn queue, the
// in-flight handle (kept in `chatRuntime`, not in the reactive store —
// AbortController cannot be proxied), and the status pill. The
// assistant reply renders into the imperative island
// (`store.chat.streaming`); at stream end the whole session is reloaded
// into the store so the final render patches through the vdom once.
// Cross-module calls go through `chatRuntime.deps` (wired by chat.js).

const appendBubble = (...a) => chatRuntime.deps.appendBubble(...a);
const appendError = (...a) => chatRuntime.deps.appendError(...a);
const beginStream = (...a) => chatRuntime.deps.beginStream(...a);
const streamElFor = (...a) => chatRuntime.deps.streamElFor(...a);
const scheduleMarkdownRender = (...a) => chatRuntime.deps.scheduleMarkdownRender(...a);
const renderModelNotFoundIfApplicable = (...a) => chatRuntime.deps.renderModelNotFoundIfApplicable(...a);
const maybeFetchLinkPreview = (...a) => chatRuntime.deps.maybeFetchLinkPreview(...a);
const appendToolBubble = (...a) => chatRuntime.deps.appendToolBubble(...a);
const resolveToolBubble = (...a) => chatRuntime.deps.resolveToolBubble(...a);
const applyRoundPaused = (...a) => chatRuntime.deps.applyRoundPaused(...a);
const clearRoundPaused = (...a) => chatRuntime.deps.clearRoundPaused(...a);
const setAssistantToolPending = (...a) => chatRuntime.deps.setAssistantToolPending(...a);
const finalizeAssistantForToolResult = (...a) => chatRuntime.deps.finalizeAssistantForToolResult(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const renderSessionList = (...a) => chatRuntime.deps.renderSessionList(...a);
const maybeBuildLocationBlock = () => chatRuntime.deps.maybeBuildLocationBlock();
const maybeBuildTimezoneBlock = () => chatRuntime.deps.maybeBuildTimezoneBlock();
const getAudioCapture = () => chatRuntime.deps.getAudioCapture?.();
const getOrCreateTtsPlayer = () => chatRuntime.deps.getOrCreateTtsPlayer();

function inflight() { return chatRuntime.inflight; }

const inputEl = () => $("chat-input");
const modelEl = () => $("chat-model");
const systemEl = () => $("chat-system");
const tempEl = () => $("chat-temperature");

// ---- Status pill -----------------------------------------------------------

let lastAudioStatus = { text: "idle", cls: "idle" };
let lastStreamState = null; // null when no reply in flight, else { text, cls }
export function renderStatus() {
  const { text, cls } = lastStreamState ?? lastAudioStatus;
  store.chat.statusText = text;
  store.chat.statusClass = "status " + cls;
}
export function setAudioStatus(text, cls) {
  lastAudioStatus = { text, cls };
  renderStatus();
}
export function setStreamState(state) {
  lastStreamState = state;
  renderStatus();
}

export function setStreamingUi(streaming) {
  // 6c-4: the composer view binds send/stop visibility and the input
  // disabled state from this event; the DOM toggles here would fight
  // the vdom bindings on the Vue-rendered buttons.
  if (!streaming) inputEl().focus();
  window.dispatchEvent(new CustomEvent("chat-stream-state", {
    detail: { streaming: streaming === true },
  }));
}

// ---- Turn queue --------------------------------------------------------------
// Serialize user turns so a reply never overlaps another reply. The
// queue lives in `chatRuntime.turnQueue` (plain Promise, not reactive).

export function enqueueTurn(fn) {
  chatRuntime.turnQueue = chatRuntime.turnQueue.then(fn, fn);
  return chatRuntime.turnQueue;
}
export function resetTurnQueue() {
  chatRuntime.turnQueue = Promise.resolve();
}

// ---- Streaming reply ---------------------------------------------------------

export async function streamReply(sessionId, userText, opts = {}) {
  // A queued turn (approval sentinel, edit-regenerate) can start after
  // the user switched to another session — never stream into a pane
  // that no longer shows this session.
  if (sessionId !== activeSessionId()) return;
  const serverSid = await getServerSessionId();
  // Build the request from the captured history (the user turn was
  // already appended by `submitUserTurn`, so the last entry IS the
  // new user message — we re-include it explicitly so we don't depend
  // on history-load timing).
  const history = loadHistory(sessionId);
  const last = history[history.length - 1];
  const tailIsUserTurn = Boolean(last && last.role === "user");
  if (!tailIsUserTurn && userText == null) return; // nothing to reply to
  const earlier = tailIsUserTurn ? history.slice(0, -1) : history;

  const model = modelEl().value || undefined;
  // Park the in-flight assistant reply in the imperative island: the
  // view renders an empty streaming bubble and exposes it through
  // `window.__nagentChatMessages.streamEl()`; per-token markdown writes
  // go to that element only (P1), and the final render swaps it for a
  // committed bubble through the vdom once (P2).
  beginStream(sessionId, model);
  const assistantEl = await streamElFor();
  if (!assistantEl) return;
  assistantEl.classList.add("chat-message--streaming");
  const loader = document.createElement("span");
  loader.className = "chat-loader";
  loader.setAttribute("role", "status");
  loader.setAttribute("aria-label", "Loading response");
  loader.innerHTML = '<span class="dot"></span>'
    + '<span class="dot"></span>'
    + '<span class="dot"></span>';
  assistantEl.appendChild(loader);

  const controller = new AbortController();
  chatRuntime.inflight = { controller, assistantEl, model, sessionId };
  setStreamingUi(true);
  setStreamState({ text: "Loading model…", cls: "loading" });
  getAudioCapture()?.stop();

  const ttsSettings = getTtsSettings();
  const tts = ttsSettings.enabled ? getOrCreateTtsPlayer() : null;
  if (tts && ttsSettings.stopOnSend) tts.stopAll();

  const messages = [
    ...(systemEl().value.trim()
      ? [{ role: "system", content: systemEl().value.trim() }]
      : []),
    ...toWireMessages(earlier),
    { role: "user", content: userText != null ? userText : last.content },
  ];
  // The location block is *ephemeral*: it travels only in the
  // request payload for this turn and is never written back to the
  // session history.
  const locBlock = maybeBuildLocationBlock();
  if (locBlock) messages.unshift(locBlock);
  // Same ephemerality rule as the location block: the timezone is
  // recomputed on every turn and never persisted into the history.
  const tzBlock = maybeBuildTimezoneBlock();
  if (tzBlock) messages.unshift(tzBlock);
  // Ephemeral attachments hint (composer's staged documents).
  if (opts.attachmentsHint) {
    messages.unshift({ role: "system", content: opts.attachmentsHint });
  }
  const body = { messages, stream: true };
  const temperature = parseFloat(tempEl().value);
  if (Number.isFinite(temperature)) body.temperature = temperature;
  if (model) body.model = model;
  // Plan 1796759253278: attach the session's dev sandbox (id only —
  // the server resolves + ownership-checks it and strips the key
  // before forwarding upstream).
  const sandboxId = await currentSandboxIdForSend();
  if (sandboxId) body.sandbox = sandboxId;

  let accumulated = "";
  let accumulatedReasoning = "";
  // The reasoning pill is created on the first `delta.reasoning` and is
  // kept in a local handle: re-reading it from the DOM on every token
  // would restart its pulse animation and lose the live counter.
  let reasoningTrace = null;
  const streamStartedAt = Date.now();
  let finalSource = "";
  let streamingStarted = false;
  try {
    const resp = await fetch("/v1/chat/completions", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Chat-Session-Id": serverSid,
        ...window.nagentAuth?.csrfHeaders(),
      },
      body: JSON.stringify(body),
      signal: controller.signal,
    });
    if (!resp.ok) {
      const errBody = await resp.text().catch(() => "");
      throw new Error(`HTTP ${resp.status}: ${errBody || resp.statusText}`);
    }
    if (!resp.body) throw new Error("response has no body");

    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    let currentEventName = "";
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let sep;
      while ((sep = buffer.indexOf("\n\n")) !== -1) {
        const raw = buffer.slice(0, sep);
        buffer = buffer.slice(sep + 2);
        currentEventName = "";
        let dataPayload = "";
        for (const line of raw.split("\n")) {
          if (!line) continue;
          if (line.startsWith(":")) continue; // SSE comment
          if (line.startsWith("event:")) {
            currentEventName = line.slice(6).trim();
            continue;
          }
          if (line.startsWith("data:")) {
            if (dataPayload.length > 0) dataPayload += "\n";
            dataPayload += line.slice(5).replace(/^ /, "");
            continue;
          }
        }
        if (currentEventName === "tool_call") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              appendToolBubble(sessionId, evt, assistantEl);
              setStreamState({ text: `Working…`, cls: "connecting" });
            } catch (e) {
              console.warn("tool_call parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "tool_result") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              resolveToolBubble(sessionId, evt);
            } catch (e) {
              console.warn("tool_result parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "error") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              appendError(evt?.detail || evt?.error || "agent loop error");
            } catch (_e) {
              appendError("agent loop error");
            }
          }
          continue;
        }
        if (currentEventName === "round_paused") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              applyRoundPaused(evt);
            } catch (e) {
              console.warn("round_paused parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (!dataPayload) continue;
        const payload = dataPayload.trim();
        if (payload === "[DONE]") { reader.cancel(); break; }
        try {
          const evt = JSON.parse(payload);
          const deltaObj = evt?.choices?.[0]?.delta || {};
          const contentDelta = typeof deltaObj.content === "string"
            ? deltaObj.content
            : "";
          const reasoningDelta = typeof deltaObj.reasoning === "string"
            ? deltaObj.reasoning
            : "";
          if (reasoningDelta.length > 0) {
            accumulatedReasoning += reasoningDelta;
            if (!reasoningTrace) {
              reasoningTrace = createLiveReasoningBlock(streamStartedAt);
              assistantEl._reasoningEl = reasoningTrace.el;
              assistantEl.insertBefore(reasoningTrace.el, assistantEl.firstChild);
            }
            reasoningTrace.append(reasoningDelta);
            if (!streamingStarted) {
              streamingStarted = true;
              setStreamState({ text: "Reasoning…", cls: "connecting" });
              const loaderEl = assistantEl.querySelector(".chat-loader");
              if (loaderEl) loaderEl.remove();
              chatRuntime.deps.ensureReplayButton?.(assistantEl);
            }
            scrollMessagesToBottom();
          }
          if (contentDelta.length > 0) {
            // The answer started: the reasoning pill stops "Thinking…"
            // and freezes the duration it took, like a settled turn.
            if (reasoningTrace) reasoningTrace.settle();
            if (!streamingStarted) {
              streamingStarted = true;
              setStreamState({ text: "Streaming…", cls: "connecting" });
              const loaderEl = assistantEl.querySelector(".chat-loader");
              if (loaderEl) loaderEl.remove();
              chatRuntime.deps.ensureReplayButton?.(assistantEl);
            } else if (reasoningDelta.length === 0) {
              setStreamState({ text: "Streaming…", cls: "connecting" });
            }
            accumulated += contentDelta;
            scheduleMarkdownRender(assistantEl, () => accumulated);
            scrollMessagesToBottom();
            if (tts) tts.feed(sanitizeForTts(contentDelta));
          }
        } catch (_e) { /* skip malformed line */ }
      }
    }
    finalSource = accumulated;
    if (reasoningTrace) reasoningTrace.finish();
    if (finalSource.length === 0 && accumulatedReasoning.length > 0) {
      finalSource = "[reasoning only — no answer received]";
      const note = document.createElement("p");
      note.className = "chat-message__reasoning-only-note";
      note.textContent = finalSource;
      const reasoningEl = assistantEl.querySelector(".chat-message__reasoning");
      assistantEl.insertBefore(note, reasoningEl);
    }
    if (tts) tts.flush();
  } catch (e) {
    if (e?.name === "AbortError") {
      if (accumulated) {
        chatRuntime.deps.applyMarkdown?.(assistantEl, accumulated);
        finalSource = accumulated;
      } else {
        assistantEl.textContent = "(stopped)";
        finalSource = "(stopped)";
      }
      if (tts) tts.stopAll();
    } else {
      const handled = await renderModelNotFoundIfApplicable(assistantEl, e);
      if (!handled) {
        const errText = `[error] ${e?.message || e}`;
        assistantEl.textContent = errText;
        finalSource = errText;
        appendError(e?.message || String(e));
      }
      if (tts) tts.stopAll();
    }
  } finally {
    if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
      setAssistantToolPending(assistantEl, false);
    }
    if (assistantEl) {
      assistantEl.classList.remove("chat-message--streaming");
      const footer = assistantEl.querySelector(".chat-message__tools-summary");
      if (footer) footer.open = false;
    }
    const inf = inflight();
    if (inf?.weatherFinalizeEl && assistantEl) {
      try {
        finalizeAssistantForToolResult(inf.weatherFinalizeEl, assistantEl);
      } catch (e) {
        console.warn("weather finalizer failed:", e);
      }
    }
    // Persist the raw markdown source (or the error/stopped marker)
    // into the session the request was started against.
    const targetSessionId = inf?.sessionId || sessionId;
    const h = loadHistory(targetSessionId);
    const assistantMessageId = mintMessageId();
    // The pill's duration is persisted with the trace so a reload shows
    // "Thought for 9s" instead of the generic "Reasoning" label.
    const reasoningMs = accumulatedReasoning
      ? Math.max(0, Date.now() - streamStartedAt)
      : undefined;
    h.push({
      id: assistantMessageId,
      role: "assistant",
      content: finalSource,
      ts: Date.now(),
      model,
      version: 1,
      reasoning: accumulatedReasoning ? accumulatedReasoning : undefined,
      reasoningMs,
    });
    saveHistory(targetSessionId, h);
    if (assistantEl) {
      assistantEl.dataset.messageId = assistantMessageId;
      assistantEl.dataset.version = "1";
      assistantEl._rawText = finalSource;
    }
    touchSession(targetSessionId);
    renderSessionList();
    refreshExportMenuVisibility(activeSessionId());
    appendMessageToServer(targetSessionId, {
      id: assistantMessageId,
      role: "assistant",
      content: finalSource,
      model,
      reasoning: accumulatedReasoning ? accumulatedReasoning : undefined,
      reasoningMs,
    }).then((assignedId) => {
      if (assignedId && assignedId !== assistantMessageId) {
        const h2 = loadHistory(targetSessionId);
        const idx = h2.findIndex((m) => m.id === assistantMessageId);
        if (idx !== -1) {
          h2[idx].id = assignedId;
          saveHistory(targetSessionId, h2);
        }
        const rec = findViewMessage(assistantMessageId);
        if (rec) rec.id = assignedId;
        bumpRev();
      }
    }).catch((e) => {
      console.warn("chat.js: appendMessageToServer (assistant) failed", e);
    });
    chatRuntime.inflight = null;
    setStreamState(null);
    setStreamingUi(false);
    // Swap the imperative island for the committed bubble through the
    // vdom once: reload the session into the store (picks up the
    // tool-call rows persisted mid-stream too) when the streamed
    // session is still the one on screen.
    if (targetSessionId === activeSessionId()) {
      reloadActiveSessionIntoStore(targetSessionId);
    } else {
      setStreaming(null);
    }
  }
}

// ---- User turn entry points --------------------------------------------------

export async function submitUserTurn(sessionId, text) {
  const trimmed = (text || "").trim();
  if (!trimmed) return;
  clearRoundPaused();
  const { hint, summaries } = window.__nagentAttachments?.consumeOnSend()
    ?? { hint: "", summaries: [] };
  const userRecord = appendBubble("user", trimmed, { sessionId, attachments: summaries });
  if (userRecord) {
    maybeFetchLinkPreview(sessionId, userRecord.id, trimmed);
  }
  await streamReply(sessionId, trimmed, { attachmentsHint: hint });
}

export function sendTyped(textOverride) {
  const input = document.getElementById("chat-input");
  const text = textOverride != null ? textOverride : input?.value;
  if (textOverride == null && input) input.value = "";
  const sessionId = activeSessionId();
  enqueueTurn(() => submitUserTurn(sessionId, text));
}

export function receiveTranscript(text) {
  const sessionId = activeSessionId();
  enqueueTurn(() => submitUserTurn(sessionId, text));
}

export function stop() {
  if (chatRuntime.inflight) chatRuntime.inflight.controller.abort();
}
