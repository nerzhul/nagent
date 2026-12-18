import { AudioCapture } from "/static/audio.js";
import { NagentTts } from "/static/tts.js";
import * as Documents from "/static/documents.js";
import { store, chatRuntime } from "/static/store.js";
import { findViewMessage } from "/static/chat/messages.js";
import { $ } from "/static/chat/dom.js";
import {
  loadSelectedModel,
  saveSelectedModel,
  CHAT_MODEL_KEY,
} from "/static/chat-sessions.js";
import {
  runSessionExport,
  refreshExportMenuVisibility,
} from "/static/chat/session-export.js";
import {
  initSlashCommands,
} from "/static/chat/slash.js";
import {
  TTS_LS_ENABLED,
  TTS_LS_VOICE_EN,
  TTS_LS_VOICE_FR,
  TTS_LS_SPEED,
  TTS_LS_AUTOPLAY,
  TTS_LS_STOPSEND,
  sanitizeForTts,
  getTtsSettings,
  resolveTtsVoice,
  refreshReplayButtonVisibility,
} from "/static/chat/tts.js";
import {
  expandReasoningByDefault,
  setExpandReasoningByDefault,
} from "/static/chat/reasoning-prefs.js";
import {
  syncModelButton,
  getModelCombo,
} from "/static/chat-model-combo.js";
import { mode } from "/static/mode.js";
import { isWired, markWired } from "/static/wired.js";
import {
  nagentFeatures,
  feature,
  chatAvailable,
  subscribeFeatures,
  refreshFeatures,
  featuresReady,
} from "/static/chat/features.js";
import { isHistoryLoadedFromServer } from "/static/chat/server-sync.js";
import {
  appendBubble,
  appendError,
  appendNotice,
  beginStream,
  streamElFor,
  scheduleMarkdownRender,
  applyMarkdown,
  applyMarkdownBlock,
  renderModelNotFoundIfApplicable,
  renderTemperatureLockedIfApplicable,
  maybeFetchLinkPreview,
  ensureReplayButton,
  renderHistory,
  copyMessageById,
  startEditById,
  cancelEditById,
  commitEditById,
  regenerateLastAssistant,
  forkFromMessage,
} from "/static/chat/render.js";
import {
  appendToolBubble,
  resolveToolBubble,
  applyRoundPaused,
  clearRoundPaused,
  setAssistantToolPending,
  finalizeAssistantForToolResult,
} from "/static/chat/tools.js";
import {
  streamReply,
  sendTyped,
  receiveTranscript,
  stop,
  enqueueTurn,
  resetTurnQueue,
  setStreamState,
  setAudioStatus,
  renderStatus,
  setStreamingUi,
  submitUserTurn,
} from "/static/chat/stream.js";
import {
  activeSessionId,
  deleteSession,
  switchToSession,
  newSession,
  renderSessionList,
  syncComposerModel,
  wireChatSidebarOnce,
  wireSessionListEvents,
  chatSessionsReady,
} from "/static/chat/sessions.js";
import {
  maybeBuildLocationBlock,
  maybeBuildTimezoneBlock,
  wireLocationControlsOnce,
  bootLocationUi,
  refreshAllSettingsUi,
} from "/static/chat/location.js";
import { lsGet, lsSet, lsGetBool, lsGetNum, lsSetSession, togglePinnedMessage, getPushToTalkMode, setPushToTalkMode } from "/static/chat/prefs.js";
import { createVoiceCommandGate } from "/static/chat/voice-commands.js";
import { initOutbox } from "/static/chat/queue.js";

export {
  ensureServerSessionId,
  refreshServerSessionId,
  getServerSessionId,
} from "/static/chat/server-sync.js";
export { readNagentConfig } from "/static/chat/features.js";

initSlashCommands({ sendTyped });

initOutbox({
  send: (text) => {
    const sid = activeSessionId();
    if (!sid) return Promise.resolve();
    return submitUserTurn(sid, text);
  },
});

Object.assign(chatRuntime.deps, {
  activeSessionId,
  renderHistory,
  appendBubble,
  appendError,
  appendNotice,
  beginStream,
  streamElFor,
  scheduleMarkdownRender,
  applyMarkdown,
  applyMarkdownBlock,
  renderModelNotFoundIfApplicable,
  renderTemperatureLockedIfApplicable,
  maybeFetchLinkPreview,
  ensureReplayButton,
  appendToolBubble,
  resolveToolBubble,
  applyRoundPaused,
  clearRoundPaused,
  setAssistantToolPending,
  finalizeAssistantForToolResult,
  streamReply,
  enqueueTurn,
  resetTurnQueue,
  setStreamState,
  setAudioStatus,
  renderStatus,
  setStreamingUi,
  renderSessionList,
  deleteSession,
  switchToSession,
  newSession,
  maybeBuildLocationBlock,
  maybeBuildTimezoneBlock,
  replayMessage: (...a) => replayMessage(...a),
  getAudioCapture: () => audioCapture,
  getOrCreateTtsPlayer: () => getOrCreateTtsPlayer(),
});

function wireMessageActionsOnce() {
  document.addEventListener("nagent:message-action", async (e) => {
    const { action, messageId } = e.detail || {};
    if (!messageId) return;
    if (action === "copy") {
      const ok = await copyMessageById(messageId);
      document.dispatchEvent(new CustomEvent("nagent:message-copied", {
        detail: { messageId, ok },
      }));
    } else if (action === "edit") {
      startEditById(messageId);
    } else if (action === "regenerate") {
      regenerateLastAssistant();
    } else if (action === "fork") {
      forkFromMessage(messageId);
    } else if (action === "replay") {
      replayMessageById(messageId);
    } else if (action === "pin") {
      const sid = store.chat.sessionId || activeSessionId();
      store.chat.pinned = togglePinnedMessage(sid, messageId);
      store.chat.rev += 1;
    }
  });
  document.addEventListener("nagent:message-edit", (e) => {
    const { messageId, text } = e.detail || {};
    if (messageId) commitEditById(messageId, text);
  });
  document.addEventListener("nagent:message-edit-cancel", (e) => {
    const { messageId } = e.detail || {};
    if (messageId) cancelEditById(messageId);
  });
}
window.addEventListener("app-shell-mounted", wireMessageActionsOnce);
wireMessageActionsOnce();

const formEl       = () => $("chat-form");
const modelEl      = () => $("chat-model");
const disabledNoticeEl = () => $("chat-disabled-notice");

let _modelChangeWired = false;
let modelsLoaded = false;

async function loadAgentsBanner() {
  try {
    const r = await fetch("/v1/agents", { cache: "no-store" });
    if (!r.ok) {
      store.chat.agentsNames = "";
      store.chat.agentsVisible = false;
      return;
    }
    const body = await r.json();
    const agents = Array.isArray(body?.data) ? body.data : [];
    store.chat.agentsNames = agents.map((a) => a.name).join(", ");
    store.chat.agentsVisible = agents.length > 0;
  } catch {
    store.chat.agentsNames = "";
    store.chat.agentsVisible = false;
  }
}

function loadModels() {
  const chatHeaderEl = document.querySelector(".chat-header");
  const voiceGraphEl = document.querySelector(".voice-graph");
  const inDiscussionView = chatHeaderEl !== null;
  const noticeEl = disabledNoticeEl();
  const form = formEl();
  const modelSelect = modelEl();
  const llmOn = chatAvailable();
  if (!llmOn) {
    if (noticeEl) noticeEl.hidden = false;
    if (form) form.hidden = true;
    if (inDiscussionView) {
      chatHeaderEl.hidden = true;
      if (voiceGraphEl) voiceGraphEl.hidden = true;
    }
    store.chat.statusText = "disabled";
    store.chat.statusClass = "status idle";
    modelsLoaded = true;
    return;
  }
  if (noticeEl) noticeEl.hidden = true;
  if (form) form.hidden = false;
  if (inDiscussionView) {
    chatHeaderEl.hidden = false;
    if (voiceGraphEl) voiceGraphEl.hidden = false;
  }
  chatRuntime.deps.renderStatus?.();

  const groups = Array.isArray(nagentFeatures.llm_model_groups)
    && nagentFeatures.llm_model_groups.length > 0
    ? nagentFeatures.llm_model_groups
    : [{
        provider: "internal",
        scope: "internal",
        label: "Internal",
        models: (Array.isArray(nagentFeatures.llm_models) ? nagentFeatures.llm_models : [])
          .map((id) => ({ id, full_id: `internal/${id}` })),
      }];

  if (modelSelect) {
    modelSelect.innerHTML = "";
    const flat = [];
    if (groups.every((g) => !Array.isArray(g.models) || g.models.length === 0)) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "(no models)";
      modelSelect.appendChild(opt);
      getModelCombo()?.setGroups([]);
      modelsLoaded = true;
      syncModelButton();
      return;
    }
    for (const g of groups) {
      for (const m of g.models || []) {
        const fullId = m.full_id || m.id || "";
        const opt = document.createElement("option");
        opt.value = fullId;
        opt.textContent = m.id || "(unnamed)";
        modelSelect.appendChild(opt);
        flat.push(fullId);
      }
    }
    const saved = loadSelectedModel();
    if (saved && flat.includes(saved)) {
      modelSelect.value = saved;
    }
    syncComposerModel(activeSessionId());
    getModelCombo()?.setGroups(groups);
    getModelCombo()?.sync();
    syncModelButton();
    if (!_modelChangeWired && modelSelect.addEventListener) {
      _modelChangeWired = true;
      modelSelect.addEventListener("change", () => {
        saveSelectedModel(modelSelect.value);
        lsSetSession(CHAT_MODEL_KEY, activeSessionId(), modelSelect.value);
        document.dispatchEvent(new CustomEvent("nagent:model-selected", {
          detail: { value: modelSelect.value },
        }));
      });
    }
    document.dispatchEvent(new CustomEvent("nagent:model-selected", {
      detail: { value: modelSelect.value },
    }));
  }
  modelsLoaded = true;
}

function wireFormOnce() {
  const form = document.getElementById("chat-form");
  if (!form || isWired(form)) return;
  markWired(form);

  document.addEventListener("nagent:composer-send", (e) => {
    sendTyped(String(e.detail?.text ?? ""));
  });
  document.addEventListener("nagent:composer-stop", () => stop());
  const exportMenu = document.getElementById("chat-export-menu");
  if (exportMenu) {
    exportMenu.addEventListener("click", (e) => {
      const target = e.target.closest("[data-format]");
      if (!target) return;
      e.preventDefault();
      void runSessionExport(activeSessionId(), target.dataset.format);
    });
  }
  refreshExportMenuVisibility(activeSessionId());
}
window.addEventListener("app-shell-mounted", wireFormOnce);
wireFormOnce();

let _chatBooted = false;
async function bootChatSessions() {
  if (_chatBooted) return;
  _chatBooted = true;
  await featuresReady();
  await chatSessionsReady();
  const sid = activeSessionId();
  renderSessionList();
  void renderHistory(sid);
  Documents.setSessionId(sid);
}

subscribeFeatures((f) => {
  if (!f || !f.chat_messages) return;
  const sid = activeSessionId();
  if (sid && !isHistoryLoadedFromServer(sid)) void renderHistory(sid);
});

function rehydrateAfterMount() {
  void bootChatSessions();
  subscribeFeatures(loadModels);
  refreshFeatures();
  applyFeatureGates();
}

function applyFeatureGates() {
  const discussionBtn = document.getElementById("mode-discussion-btn");
  if (discussionBtn) {
    discussionBtn.hidden = !chatAvailable();
  }
  const attachBtn = document.getElementById("chat-attach-btn");
  const attachTray = document.getElementById("chat-attach-chips");
  if (attachBtn) attachBtn.toggleAttribute("hidden", !feature("documents"));
  if (attachTray) attachTray.toggleAttribute("hidden", !feature("documents"));

  const sttOff = !feature("stt");
  for (const id of [
    "record-btn",
    "lang-select",
    "translate-check",
    "inactivity-check",
    "voice-graph-transcript",
    "chat-record-btn",
    "chat-translate-check",
    "chat-backend-info",
    "voice-graph-discussion",
  ]) {
    const el = document.getElementById(id);
    if (el) el.toggleAttribute("hidden", sttOff);
  }

  for (const sel of [".chat-audio", "#view-transcript > .controls"]) {
    const el = document.querySelector(sel);
    if (el) el.toggleAttribute("hidden", sttOff);
  }
  document.body.classList.toggle("stt-disabled", sttOff);

  const ttsOff = !feature("tts");
  const ttsLabel = document.getElementById("chat-tts-label");
  if (ttsLabel) ttsLabel.toggleAttribute("hidden", ttsOff);
  const ttsSettings = document.getElementById("chat-tts-settings");
  if (ttsSettings) {
    const ttsCheck = document.getElementById("chat-tts-check");
    ttsSettings.toggleAttribute("hidden", ttsOff || !ttsCheck?.checked);
  }
  document.body.classList.toggle("tts-disabled", ttsOff);

  const sheetBtn = document.getElementById("chat-settings-btn");
  if (sheetBtn) sheetBtn.toggleAttribute("hidden", sttOff && ttsOff);
  const activityBtn = document.getElementById("chat-activity-btn");
  if (activityBtn) activityBtn.toggleAttribute("hidden", !feature("reminders"));
  refreshReplayButtonVisibility();

  const exportMenu = document.getElementById("chat-export-menu");
  if (exportMenu) {
    exportMenu.toggleAttribute("hidden", !feature("chat_messages"));
  }
  document.body.classList.toggle(
    "chat-messages-disabled",
    !feature("chat_messages"),
  );
}

subscribeFeatures(applyFeatureGates);
window.addEventListener("app-shell-mounted", rehydrateAfterMount);
rehydrateAfterMount();

document.addEventListener("keydown", (e) => {
  if (mode.current() !== "discussion") return;
  if (!feature("stt")) return;
  if (e.key !== "D" && e.key !== "d") return;
  if (!e.shiftKey) return;
  if (!e.ctrlKey && !e.metaKey) return;
  if (e.altKey) return;
  e.preventDefault();
  audioCapture?.toggle();
});

let pttHoldActive = false;
let pttOurs = false;

document.addEventListener("keydown", (e) => {
  if (mode.current() !== "discussion") return;
  if (!feature("stt")) return;
  if (getPushToTalkMode() !== "hold") return;
  if (e.code !== "Space") return;
  if (e.repeat) return;
  const input = document.getElementById("chat-input");
  if (document.activeElement !== input) return;
  if (audioCapture?.isRecording()) return;
  e.preventDefault();
  pttHoldActive = true;
  pttOurs = true;
  void (async () => {
    try {
      await audioCapture?.toggle();
    } catch (_e) {
      return;
    }
    if (!pttHoldActive && pttOurs && audioCapture?.isRecording()) {
      audioCapture.stop();
      pttOurs = false;
    }
  })();
});

document.addEventListener("keyup", (e) => {
  if (e.code !== "Space") return;
  if (!pttOurs) return;
  pttHoldActive = false;
  if (audioCapture?.isRecording()) {
    audioCapture.stop();
  }
  pttOurs = false;
});

function wirePushToTalkOnce() {
  const sel = document.getElementById("chat-ptt-mode");
  if (!sel || isWired(sel)) return;
  markWired(sel);
  sel.value = getPushToTalkMode();
  sel.addEventListener("change", () => {
    setPushToTalkMode(sel.value === "hold" ? "hold" : "click");
  });
}
window.addEventListener("app-shell-mounted", wirePushToTalkOnce);
wirePushToTalkOnce();

let audioCapture = null;
const voiceCommandGate = createVoiceCommandGate({
  stop: () => audioCapture?.stop(),
  "new-chat": () => { void newSession(); },
  clear: () => {
    document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
      detail: { text: "" },
    }));
  },
  send: () => {
    const input = document.getElementById("chat-input");
    const text = input ? input.value : "";
    document.dispatchEvent(new CustomEvent("nagent:composer-send", {
      detail: { text },
    }));
    document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
      detail: { text: "" },
    }));
  },
});

function initAudioCaptureOnce() {
  if (audioCapture) return;
  const buttonEl = document.getElementById("chat-record-btn");
  if (!buttonEl) return; 
  audioCapture = new AudioCapture({
    buttonEl,
    statusEl: null,
    canvasEl: document.getElementById("voice-graph-discussion-canvas"),
    levelEl:  document.getElementById("voice-graph-discussion-level"),
    graphEl:  document.getElementById("voice-graph-discussion"),
    containerEl: document.getElementById("view-discussion"),
    langSelectEl: document.getElementById("chat-lang-select"),
    translateCheckEl: document.getElementById("chat-translate-check"),
    backendInfoEl: document.getElementById("chat-backend-info"),
    onFinalTranscript: (text) => {
      if (voiceCommandGate.shouldSuppressFinal()) return;
      if (text && text.trim()) receiveTranscript(text);
    },
    onPartialTranscript: (text) => {
      if (text && text.trim()) {
        voiceCommandGate.onPartial(text);
        chatRuntime.deps.setAudioStatus?.(`listening: ${text}`, "recording");
      }
    },
    onError: (code, message) => {
      appendError(`audio ${code}: ${message}`);
    },
    onStatusChange: (text, cls) => {
      if (cls === "recording") voiceCommandGate.reset();
      chatRuntime.deps.setAudioStatus?.(text, cls);
    },
  });
}
window.addEventListener("app-shell-mounted", initAudioCaptureOnce);
initAudioCaptureOnce();

let currentReplayButton = null;
async function replayMessage(div, btn) {
  const check = $("chat-tts-check");
  if (check && !check.checked) {
    check.checked = true;
    check.dispatchEvent(new Event("change", { bubbles: true }));
  }
  const raw = (div.textContent || "").trim();
  if (!raw) return;
  const text = sanitizeForTts(raw);
  if (!text.trim()) return;

  if (btn.classList.contains("chat-message-replay--playing")) {
    _ttsPlayer?.stopAll();
    return;
  }

  if (currentReplayButton && currentReplayButton !== btn) {
    clearReplayPlayingState(currentReplayButton);
  }
  _ttsPlayer?.stopAll();
  await new Promise((r) => setTimeout(r, 0));
  _ttsPlayer = getOrCreateTtsPlayer();
  applyReplayPlayingState(btn);
  currentReplayButton = btn;
  try {
    await _ttsPlayer.speak(text, {
      voice: resolveTtsVoice(),
      speed: getTtsSettings().speed,
      onEnd: () => {
        if (currentReplayButton === btn) {
          clearReplayPlayingState(btn);
          currentReplayButton = null;
        }
      },
    });
  } catch (e) {
    clearReplayPlayingState(btn);
    if (currentReplayButton === btn) currentReplayButton = null;
    appendError(`TTS replay failed: ${e?.message || e}`);
  }
}

async function replayMessageById(messageId) {
  const rec = findViewMessage(messageId);
  if (!rec) return;
  const check = $("chat-tts-check");
  if (check && !check.checked) {
    check.checked = true;
    check.dispatchEvent(new Event("change", { bubbles: true }));
  }
  const raw = (rec.content || "").trim();
  if (!raw) return;
  const text = sanitizeForTts(raw);
  if (!text.trim()) return;
  if (store.chat.replaying === messageId) {
    _ttsPlayer?.stopAll();
    return;
  }
  _ttsPlayer?.stopAll();
  await new Promise((r) => setTimeout(r, 0));
  _ttsPlayer = getOrCreateTtsPlayer();
  store.chat.replaying = messageId;
  try {
    await _ttsPlayer.speak(text, {
      voice: resolveTtsVoice(),
      speed: getTtsSettings().speed,
      onEnd: () => {
        if (store.chat.replaying === messageId) store.chat.replaying = null;
      },
    });
  } catch (e) {
    if (store.chat.replaying === messageId) store.chat.replaying = null;
    appendError(`TTS replay failed: ${e?.message || e}`);
  }
  if (store.chat.replaying === messageId) store.chat.replaying = null;
}

function applyReplayPlayingState(btn) {
  btn.classList.add("chat-message-replay--playing");
  btn.setAttribute("aria-label", "Stop replay");
  btn.setAttribute("title", "Stop replay");
}

function clearReplayPlayingState(btn) {
  btn.classList.remove("chat-message-replay--playing");
  btn.setAttribute("aria-label", "Replay this message aloud");
  btn.setAttribute("title", "Replay this message aloud");
}

function wireTtsControls() {
  const check  = $("chat-tts-check");
  const settings = $("chat-tts-settings");
  const voiceEnEl = $("chat-tts-voice-en");
  const voiceFrEl = $("chat-tts-voice-fr");
  const speedEl   = $("chat-tts-speed");
  const speedDisp = $("chat-tts-speed-display");
  const autoEl    = $("chat-tts-autoplay");
  const stopEl    = $("chat-tts-stop-on-send");
  const testBtn   = $("chat-tts-test");
  if (!check) return;
  if (!settings) return;

  check.checked = lsGetBool(TTS_LS_ENABLED, false);
  if (voiceEnEl && !voiceEnEl.value) voiceEnEl.value = lsGet(TTS_LS_VOICE_EN) || "en_US-lessac-medium";
  if (voiceFrEl && !voiceFrEl.value) voiceFrEl.value = lsGet(TTS_LS_VOICE_FR) || "fr_FR-upmc-medium";
  if (speedEl) {
    speedEl.value = String(lsGetNum(TTS_LS_SPEED, 1.0));
    if (speedDisp) speedDisp.textContent = `${parseFloat(speedEl.value).toFixed(2)}x`;
  }
  if (autoEl) autoEl.checked = lsGetBool(TTS_LS_AUTOPLAY, true);
  if (stopEl) stopEl.checked = lsGetBool(TTS_LS_STOPSEND, true);

  function syncAdvancedVisibility() {
    settings.hidden = !check.checked || !feature("tts");
  }
  syncAdvancedVisibility();

  check.addEventListener("change", () => {
    lsSet(TTS_LS_ENABLED, check.checked ? "1" : "0");
    syncAdvancedVisibility();
    refreshReplayButtonVisibility();
    if (check.checked) ensureTtsAudioContext();
  });
  voiceEnEl?.addEventListener("change", () => lsSet(TTS_LS_VOICE_EN, voiceEnEl.value));
  voiceFrEl?.addEventListener("change", () => lsSet(TTS_LS_VOICE_FR, voiceFrEl.value));
  speedEl?.addEventListener("input", () => {
    if (speedDisp) speedDisp.textContent = `${parseFloat(speedEl.value).toFixed(2)}x`;
    lsSet(TTS_LS_SPEED, speedEl.value);
  });
  autoEl?.addEventListener("change", () => lsSet(TTS_LS_AUTOPLAY, autoEl.checked ? "1" : "0"));
  stopEl?.addEventListener("change", () => lsSet(TTS_LS_STOPSEND, stopEl.checked ? "1" : "0"));

  testBtn?.addEventListener("click", async () => {
    ensureTtsAudioContext();
    try {
      const tts = getOrCreateTtsPlayer();
      const resp = await fetch(NagentTts.voiceHttpUrl("/v1/audio/speech"), {
        method: "POST",
        headers: { "Content-Type": "application/json", ...NagentTts.voiceAuthHeaders(), ...window.nagentAuth?.csrfHeaders() },
        body: JSON.stringify({
          input: "Hello, this is a voice test.",
          voice: resolveTtsVoice(),
          speed: getTtsSettings().speed,
        }),
      });
      if (!resp.ok) {
        appendError(`TTS test failed (HTTP ${resp.status})`);
        return;
      }
      const buf = await resp.arrayBuffer();
      const audioBuf = await tts.decodeExternal(buf);
      tts.stopAll();
      tts.schedule(audioBuf);
    } catch (e) {
      appendError(`TTS test failed: ${e?.message || e}`);
    }
  });
}

function wireReasoningExpand() {
  const check = $("chat-reasoning-expand-check");
  if (!check) return;
  check.checked = expandReasoningByDefault();
  check.addEventListener("change", () => setExpandReasoningByDefault(check.checked));
}

let _ttsAudioCtx = null;
function ensureTtsAudioContext() {
  if (_ttsAudioCtx) return _ttsAudioCtx;
  if (typeof AudioContext === "undefined") {
    console.warn("Web Audio API not available; TTS will be silent.");
    return null;
  }
  try {
    _ttsAudioCtx = new AudioContext();
  } catch (e) {
    console.warn("AudioContext init failed:", e);
    return null;
  }
  return _ttsAudioCtx;
}

let _ttsPlayer = null;
function getOrCreateTtsPlayer() {
  if (_ttsPlayer) return _ttsPlayer;
  _ttsPlayer = NagentTts.create({
    endpoint: "/v1/audio/speech",
    voiceResolver: resolveTtsVoice,
    speed: () => getTtsSettings().speed,
  });
  return _ttsPlayer;
}

wireTtsControls();

wireReasoningExpand();

bootLocationUi();

window.addEventListener("app-shell-mounted", wireChatSidebarOnce);
wireChatSidebarOnce();
wireSessionListEvents();

window.addEventListener("app-shell-mounted", wireLocationControlsOnce);
wireLocationControlsOnce();

void bootChatSessions();

loadAgentsBanner();
Documents.initDocumentsPanel();

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) {
    refreshFeatures();
    loadAgentsBanner();
  }
});

document.addEventListener("modechange", (e) => {
  if (e?.detail?.mode === "discussion") {
    if (!modelsLoaded) loadModels();
    return;
  }
  const inf = chatRuntime.inflight;
  if (inf) inf.controller.abort();
  resetTurnQueue();
});

export const chat = {
  currentSessionId() {
    return activeSessionId();
  },
  prefill(text) {
    document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
      detail: { text: String(text) },
    }));
    const input = document.getElementById("chat-input");
    if (input) input.focus();
  },
  send(text) {
    sendTyped(String(text));
  },
  async sendNew(text) {
    await newSession();
    sendTyped(String(text));
  },
  refreshSettingsUi() {
    refreshAllSettingsUi();
  },
  speakText(text) {
    const clean = sanitizeForTts(String(text || "")).trim();
    if (!clean) return Promise.resolve();
    _ttsPlayer?.stopAll();
    const player = getOrCreateTtsPlayer();
    return player
      .speak(clean, {
        voice: resolveTtsVoice(),
        speed: getTtsSettings().speed,
      })
      .catch(() => {});
  },
};
