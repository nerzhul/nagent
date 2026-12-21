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
  CHAT_MODEL_KEY,
  TEMPERATURE_KEY,
} from "/static/chat-sessions.js";
import {
  ensureHistoryFromServer,
  serverSidForUiSession,
} from "/static/chat/server-sync.js";
import { refreshExportMenuVisibility } from "/static/chat/session-export.js";
import { chatSessionsReady } from "/static/chat/sessions.js";
import { toWireMessages } from "/static/chat-fork-core.js";
import { getTtsSettings, sanitizeForTts } from "/static/chat/tts.js";
import { createLiveReasoningBlock } from "/static/chat/reasoning.js";
import {
  appendTurnChild,
  closeTextBlock,
  currentTextBlock,
  ensureTurnBlocks,
} from "/static/chat/turn-blocks.js";
import { getPlanMode } from "/static/chat/plan-mode.js";
import { currentSandboxIdForSend } from "/static/sandboxes-view.js";
import { consumeOnSend } from "/static/composer-attachments.js";
import { clearContextUsage, setContextUsage, setRoundLatency } from "/static/chat/context-pill.js";
import { getReasoningLevelFor } from "/static/chat/reasoning-prefs.js";
import { lsGetSession } from "/static/chat/prefs.js";
import { getActivePreset, fetchPresetContent } from "/static/chat/prompt-presets.js";

const appendBubble = (...a) => chatRuntime.deps.appendBubble(...a);
const appendError = (...a) => chatRuntime.deps.appendError(...a);
const appendNotice = (...a) => chatRuntime.deps.appendNotice(...a);
const beginStream = (...a) => chatRuntime.deps.beginStream(...a);
const streamElFor = (...a) => chatRuntime.deps.streamElFor(...a);
const scheduleMarkdownRender = (...a) => chatRuntime.deps.scheduleMarkdownRender(...a);
const applyMarkdownBlock = (...a) => chatRuntime.deps.applyMarkdownBlock(...a);
const renderModelNotFoundIfApplicable = (...a) => chatRuntime.deps.renderModelNotFoundIfApplicable(...a);
const renderTemperatureLockedIfApplicable = (...a) => chatRuntime.deps.renderTemperatureLockedIfApplicable(...a);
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

  const sessionModel = lsGetSession(CHAT_MODEL_KEY, sessionId);
  const model = sessionModel || modelEl().value || undefined;

  beginStream(sessionId, model);
  const assistantEl = await streamElFor();
  if (!assistantEl) {
    setStreaming(null);
    return;
  }

  let accumulated = "";
  let accumulatedReasoning = "";
  const roundContents = [];
  let currentRound = "";
  let savedServerMessageId = null;

  let reasoningTrace = null;
  const streamStartedAt = Date.now();
  let finalSource = "";
  let streamingStarted = false;
  let tts = null;
  let turnFailed = false;
  try {
    assistantEl.classList.add("chat-message--streaming");
    const blocks = ensureTurnBlocks(assistantEl);
    const loader = document.createElement("span");
    loader.className = "chat-loader";
    loader.setAttribute("role", "status");
    loader.setAttribute("aria-label", "Loading response");
    loader.innerHTML = '<span class="dot"></span>'
      + '<span class="dot"></span>'
      + '<span class="dot"></span>';
    blocks.appendChild(loader);

    const controller = new AbortController();
    chatRuntime.inflight = { controller, assistantEl, model, sessionId };
    setStreamingUi(true);
    setStreamState({ text: "Loading model…", cls: "loading" });
    getAudioCapture()?.stop();

    const ttsSettings = getTtsSettings();
    tts = ttsSettings.enabled ? getOrCreateTtsPlayer() : null;
    if (tts && ttsSettings.stopOnSend) tts.stopAll();

    const messages = [
      ...(systemEl().value.trim()
        ? [{ role: "system", content: systemEl().value.trim() }]
        : []),
      ...toWireMessages(earlier),
      { role: "user", content: userText != null ? userText : last.content },
    ];

    const activePreset = getActivePreset();
    if (activePreset) {
      const presetContent = await fetchPresetContent(activePreset);
      if (presetContent && presetContent.trim()) {
        const presetText = presetContent.trim();
        if (messages.length > 0 && messages[0].role === "system") {
          messages[0] = {
            role: "system",
            content: `${presetText}\n\n${messages[0].content}`,
          };
        } else {
          messages.unshift({ role: "system", content: presetText });
        }
      }
    }

    const locBlock = maybeBuildLocationBlock();
    if (locBlock) messages.unshift(locBlock);

    const tzBlock = maybeBuildTimezoneBlock();
    if (tzBlock) messages.unshift(tzBlock);

    if (opts.attachmentsHint) {
      messages.unshift({ role: "system", content: opts.attachmentsHint });
    }
    const body = { messages, stream: true };
    const sessionTemp = lsGetSession(TEMPERATURE_KEY, sessionId);
    const temperature = sessionTemp != null && sessionTemp !== ""
      ? parseFloat(sessionTemp)
      : parseFloat(tempEl().value);
    if (Number.isFinite(temperature)) body.temperature = temperature;
    if (model) body.model = model;
    const reasoningLevel = getReasoningLevelFor(model || "");
    if (reasoningLevel !== "auto") body.reasoning = { level: reasoningLevel };
    if (getPlanMode()) body.plan_mode = true;

    const sandboxId = await currentSandboxIdForSend();
    if (sandboxId) body.sandbox = sandboxId;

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
      while ((sep = buffer.match(/\r?\n\r?\n/)) !== null) {
        const raw = buffer.slice(0, sep.index);
        buffer = buffer.slice(sep.index + sep[0].length);
        currentEventName = "";
        let dataPayload = "";
        for (const rawLine of raw.split("\n")) {
          const line = rawLine.replace(/\r$/, "").trimStart();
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
        if (currentEventName === "round") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              if (evt && typeof evt.duration_ms === "number") {
                setRoundLatency(evt.duration_ms);
              }
              if (evt && evt.kind === "text" && typeof evt.text === "string") {
                const block = currentTextBlock(assistantEl);
                block._roundText = evt.text;
                applyMarkdownBlock(block, evt.text);
              }
            } catch (e) {
              console.warn("round frame parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "tool_call") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              closeTextBlock(assistantEl);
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
          if (currentRound.length > 0) {
            roundContents.push(currentRound);
            currentRound = "";
          }
          closeTextBlock(assistantEl);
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
            } catch (e) {
              console.warn("message_saved parse failed:", e, `(${dataPayload.length} bytes)`);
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
          const finishReason = typeof evt?.choices?.[0]?.finish_reason === "string"
            ? evt.choices[0].finish_reason
            : "";
          if (reasoningDelta.length > 0) {
            accumulatedReasoning += reasoningDelta;
            if (!reasoningTrace) {
              reasoningTrace = createLiveReasoningBlock(streamStartedAt);
              assistantEl._reasoningEl = reasoningTrace.el;
              blocks.insertBefore(reasoningTrace.el, blocks.firstChild);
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
            const block = currentTextBlock(assistantEl);
            block._roundText = currentRound;
            scheduleMarkdownRender(block, () => block._roundText ?? "");
            scrollMessagesToBottom();
            if (tts) tts.feed(sanitizeForTts(contentDelta));
          }
          if (finishReason.length > 0 && contentDelta.length === 0
            && reasoningDelta.length === 0 && currentRound.length > 0) {
            roundContents.push(currentRound);
            currentRound = "";
          }
        } catch (e) {
          console.warn("message frame parse failed:", e, `(${payload.length} bytes)`);
        }
      }
    }
    if (currentRound.trim().length > 0) {
      applyMarkdownBlock(currentTextBlock(assistantEl), currentRound);
    }
    finalSource = accumulated;
    if (reasoningTrace) reasoningTrace.finish();
    if (currentRound.length > 0) {
      roundContents.push(currentRound);
      currentRound = "";
    }
    const lastRound = roundContents[roundContents.length - 1] ?? "";
    if (roundContents.length > 1 && lastRound.trim().length > 0) {
      finalSource = lastRound;
    }
    if (finalSource.length === 0 && accumulatedReasoning.length > 0) {
      finalSource = "[reasoning only — no answer received]";
      const note = document.createElement("p");
      note.className = "chat-message__reasoning-only-note";
      note.textContent = finalSource;
      const reasoningEl = assistantEl.querySelector(".chat-message__reasoning");
      blocks.insertBefore(note, reasoningEl ?? blocks.firstChild);
    }
    if (tts) tts.flush();
  } catch (e) {
    if (e?.name === "AbortError") {
      if (reasoningTrace) reasoningTrace.settle();
      assistantEl.querySelector(".chat-message__tool-loading")?.remove();
      assistantEl.classList.remove("chat-message--tool-pending");
      if (accumulated) {
        finalSource = accumulated;
      } else {
        const note = document.createElement("p");
        note.className = "chat-message-stopped-note";
        note.textContent = "(stopped)";
        appendTurnChild(assistantEl, note);
        finalSource = "(stopped)";
      }
      if (tts) tts.stopAll();
    } else {
      const handled = await renderModelNotFoundIfApplicable(assistantEl, e)
        || await renderTemperatureLockedIfApplicable(assistantEl, e);
      if (!handled) {
        turnFailed = true;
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
    chatRuntime.inflight = null;
    setStreamState(null);
    setStreamingUi(false);

    if (targetSessionId === activeSessionId() && !turnFailed) {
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
  const { hint, summaries, imageMarkers } = consumeOnSend() ?? {
    hint: "",
    summaries: [],
    imageMarkers: [],
  };
  const userRecord = appendBubble("user", trimmed, { sessionId, attachments: summaries });
  if (userRecord) {
    maybeFetchLinkPreview(sessionId, userRecord.id, trimmed);
  }
  const serverText =
    imageMarkers && imageMarkers.length
      ? `${trimmed}\n\n${imageMarkers.join("\n")}`
      : trimmed;
  await streamReply(sessionId, serverText, { attachmentsHint: hint });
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
