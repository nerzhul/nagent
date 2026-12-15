import { store, chatRuntime } from "/static/store.js";
import {
  scrollMessagesToBottom,
  setStreaming,
  reloadActiveSessionIntoStore,
  mintMessageId,
} from "/static/chat/messages.js";
import { $ } from "/static/chat/dom.js";
import {
  loadHistory,
  saveHistory,
  touchSession,
} from "/static/chat-sessions.js";
import {
  ensureHistoryFromServer,
  serverSidForUiSession,
} from "/static/chat/server-sync.js";
import { refreshExportMenuVisibility } from "/static/chat/session-export.js";
import { chatSessionsReady } from "/static/chat/sessions.js";
import { toWireMessages } from "/static/chat-fork-core.js";
import { getTtsSettings, sanitizeForTts } from "/static/chat/tts.js";
import { createLiveReasoningBlock, mountSettledReasoning } from "/static/chat/reasoning.js";
import { getPlanMode } from "/static/chat/plan-mode.js";
import { currentSandboxIdForSend } from "/static/sandboxes-view.js";
import { clearContextUsage, setContextUsage } from "/static/chat/context-pill.js";

const appendBubble = (...a) => chatRuntime.deps.appendBubble(...a);
const appendError = (...a) => chatRuntime.deps.appendError(...a);
const appendNotice = (...a) => chatRuntime.deps.appendNotice(...a);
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

function appendContextOrGenericError(evt) {
  if (evt?.type === "context_length_exceeded" || evt?.error === "context_length_exceeded") {
    const parts = [evt.detail || "The conversation no longer fits the model's context window."];
    if (Array.isArray(evt.hints) && evt.hints.length) {
      parts.push("What you can do:\n" + evt.hints.map((h) => "- " + h).join("\n"));
    }
    appendError(parts.join("\n\n"));
    return;
  }
  appendError(evt?.detail || evt?.error || "agent loop error");
}

function markContextCompacted(stats) {
  const before = Number(stats?.before_units);
  const after = Number(stats?.after_units);
  if (!Number.isFinite(before) || !Number.isFinite(after)) return;
  const summarized = stats?.summarized !== false;
  appendNotice(summarized
    ? `⟲ Compacted earlier messages into a summary (${before} → ${after} units)`
    : `⟲ Dropped ${Math.max(before - after, 0)} earlier messages to fit the context window (${after} units kept)`);
}

const inputEl = () => $("chat-input");
const modelEl = () => $("chat-model");
const systemEl = () => $("chat-system");
const tempEl = () => $("chat-temperature");
const reasoningEl = () => $("chat-reasoning");

let lastAudioStatus = { text: "idle", cls: "idle" };
let lastStreamState = null; 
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
  if (!streaming) inputEl().focus();
  window.dispatchEvent(new CustomEvent("chat-stream-state", {
    detail: { streaming: streaming === true },
  }));
}

export function enqueueTurn(fn) {
  chatRuntime.turnQueue = chatRuntime.turnQueue.then(fn, fn);
  return chatRuntime.turnQueue;
}
export function resetTurnQueue() {
  chatRuntime.turnQueue = Promise.resolve();
}

export async function streamReply(sessionId, userText, opts = {}) {
  if (sessionId !== activeSessionId()) return;
  const serverSid = await serverSidForUiSession(sessionId);

  await ensureHistoryFromServer(sessionId);
  const history = loadHistory(sessionId);
  const last = history[history.length - 1];
  const tailIsUserTurn = Boolean(last && last.role === "user");
  if (!tailIsUserTurn && userText == null) return; 
  const earlier = tailIsUserTurn ? history.slice(0, -1) : history;

  const model = modelEl().value || undefined;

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

  const locBlock = maybeBuildLocationBlock();
  if (locBlock) messages.unshift(locBlock);

  const tzBlock = maybeBuildTimezoneBlock();
  if (tzBlock) messages.unshift(tzBlock);

  if (opts.attachmentsHint) {
    messages.unshift({ role: "system", content: opts.attachmentsHint });
  }
  const body = { messages, stream: true };
  const temperature = parseFloat(tempEl().value);
  if (Number.isFinite(temperature)) body.temperature = temperature;
  if (model) body.model = model;
  const reasoningLevel = reasoningEl()?.value || "auto";
  if (reasoningLevel !== "auto") body.reasoning = { level: reasoningLevel };
  // Plan/Act mode (plan 1797985400000 H4): server-side-only switch —
  // the proxy strips it before the upstream ever sees it.
  if (getPlanMode()) body.plan_mode = true;

  const sandboxId = await currentSandboxIdForSend();
  if (sandboxId) body.sandbox = sandboxId;

  let accumulated = "";
  let accumulatedReasoning = "";
  // Per-round visible content: models whose template has no think
  // channel narrate in the content channel between tool rounds. The
  // rounds are kept apart so the finish path can move the narration
  // into the reasoning pill and keep only the final round as the
  // visible answer (matching the server-side split).
  const roundContents = [];
  let currentRound = "";
  let reflowNarration = null;
  let savedServerMessageId = null;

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
          if (line.startsWith(":")) continue; 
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
              // NOT a round boundary: the server emits one tool_call
              // frame per argument-fragment delta, so pushing here
              // would split a round's narration at arbitrary points
              // (the head of a sentence lands in the reasoning pill,
              // its tail in the answer bubble). Rounds end on the
              // upstream `finish_reason` frame instead.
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
              appendContextOrGenericError(evt);
            } catch (_e) {
              appendError("agent loop error");
            }
          }
          continue;
        }
        if (currentEventName === "context_usage") {
          if (dataPayload) {
            try {
              setContextUsage(JSON.parse(dataPayload.trim()));
            } catch (e) {
              console.warn("context_usage parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "context_compacted") {
          if (dataPayload) {
            try {
              markContextCompacted(JSON.parse(dataPayload.trim()));
            } catch (e) {
              console.warn("context_compacted parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "message_saved") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              if (evt && typeof evt.message_id === "string" && evt.message_id) {
                savedServerMessageId = evt.message_id;
              }
            } catch (_e) {}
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
          const finishReason = typeof evt?.choices?.[0]?.finish_reason === "string"
            ? evt.choices[0].finish_reason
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
            currentRound += contentDelta;
            scheduleMarkdownRender(assistantEl, () => accumulated);
            scrollMessagesToBottom();
            if (tts) tts.feed(sanitizeForTts(contentDelta));
          }
          // The round boundary: the upstream's last frame of a round
          // carries `finish_reason` (`stop` / `tool_calls` /
          // `length`). Pushing here segments rounds exactly like the
          // server-side `round_texts` (one entry per upstream
          // request/response cycle), so the narration fold below
          // matches what the server persists.
          if (finishReason.length > 0) {
            roundContents.push(currentRound);
            currentRound = "";
          }
        } catch (_e) {   }
      }
    }
    finalSource = accumulated;
    if (reasoningTrace) reasoningTrace.finish();
    // Safety net: a stream that ended without its last `finish_reason`
    // frame (cancelled upstream, truncated connection) would otherwise
    // leave the final round's text unpushed and the fold would pick an
    // earlier fragment as the "answer".
    if (currentRound.length > 0) {
      roundContents.push(currentRound);
      currentRound = "";
    }
    // Narration-in-content models: rounds that ended with tool calls
    // are thinking narration, not the answer. Move them into the
    // reasoning pill and keep only the final round visible, so the
    // live bubble matches what the server persists and what a reload
    // renders.
    if (
      roundContents.length > 1 &&
      (roundContents[roundContents.length - 1] ?? "").trim().length > 0
    ) {
      const narration = roundContents
        .slice(0, -1)
        .filter((r) => r.trim().length > 0)
        .join("\n\n");
      if (narration.trim().length > 0) {
        const answer = roundContents[roundContents.length - 1];
        const pill = mountSettledReasoning(
          assistantEl,
          narration,
          Math.max(0, Date.now() - streamStartedAt),
        );
        if (pill) {
          reflowNarration = narration;
          finalSource = answer;
          accumulated = answer;
          assistantEl._reasoningEl = pill;
          chatRuntime.deps.applyMarkdown?.(assistantEl, finalSource);
        }
      }
    }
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
      // Settle the trace first so a cancelled turn never leaves the
      // reasoning pill open as a wall of raw text, then keep the
      // bubble's children (pill + tool trace) and mark the answer
      // stopped instead of wiping them with textContent.
      if (reasoningTrace) reasoningTrace.settle();
      assistantEl.querySelector(".chat-message__tool-loading")?.remove();
      assistantEl.classList.remove("chat-message--tool-pending");
      if (accumulated) {
        chatRuntime.deps.applyMarkdown?.(assistantEl, accumulated);
        finalSource = accumulated;
      } else {
        const note = document.createElement("p");
        note.className = "chat-message-stopped-note";
        note.textContent = "(stopped)";
        assistantEl.appendChild(note);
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

    const targetSessionId = inf?.sessionId || sessionId;
    const h = loadHistory(targetSessionId);
    const assistantMessageId = savedServerMessageId || mintMessageId();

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
      reasoning: reflowNarration ?? (accumulatedReasoning ? accumulatedReasoning : undefined),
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
    chatRuntime.inflight = null;
    setStreamState(null);
    setStreamingUi(false);

    if (targetSessionId === activeSessionId()) {
      await reloadActiveSessionIntoStore(targetSessionId);
    } else {
      setStreaming(null);
    }
  }
}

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

function sendWhenSessionReady(text) {
  const sessionId = activeSessionId();
  if (sessionId) {
    enqueueTurn(() => submitUserTurn(sessionId, text));
    return;
  }
  void chatSessionsReady().then(() => {
    const sid = activeSessionId();
    if (sid) enqueueTurn(() => submitUserTurn(sid, text));
  });
}

export function sendTyped(textOverride) {
  const input = document.getElementById("chat-input");
  const text = textOverride != null ? textOverride : input?.value;
  if (textOverride == null && input) input.value = "";
  sendWhenSessionReady(text);
}

export function receiveTranscript(text) {
  sendWhenSessionReady(text);
}

export function stop() {
  if (chatRuntime.inflight) chatRuntime.inflight.controller.abort();
}
