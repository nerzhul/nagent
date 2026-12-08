// nagent — Discussion mode chat UI.
//
// 6c-2 split: the messages list is a keyed `v-for` in
// `chat-messages-view.js` over `store.chat.messages`; this file keeps
// the shell-side concerns — composer wiring, model picker, feature
// gates, audio capture, the TTS player + replay, and the boot sequence —
// and wires the `chatRuntime.deps` table the chat/ modules delegate
// through. Clusters:
//   chat/messages.js   store ↔ localStorage bridge (source of truth)
//   chat/render.js     markdown pipeline, bubble actions, sync pass
//   chat/stream.js     SSE reply loop, turn queue, status pill
//   chat/tools.js      tool entries, approval cards, weather widget
//   chat/sessions.js   session sidebar lifecycle
//   chat/location.js   location / timezone / memory / LLM-defaults UI
//
// Sessions: multiple independent chat threads, each with its own
// message history, persisted in `localStorage` by `chat-sessions.js`
// (per-session key `nagent.chat.session.<id>`); the legacy single-history
// layout is migrated on first boot. The wire format sent to the LLM is
// unchanged.
//
// Audio in Discussion mode: a second `AudioCapture` instance alongside
// the chat UI. When the user clicks Record, FinalTranscripts are routed
// as user turns (same path as typed messages) and the assistant reply
// streams in automatically. As soon as a transcript has been routed
// into a request, the audio session is torn down.

import { AudioCapture } from "/static/audio.js";
import { NagentTts } from "/static/tts.js";
import * as Documents from "/static/documents.js";
import { store, chatRuntime } from "/static/store.js";
import { findViewMessage } from "/static/chat/messages.js";
import { $ } from "/static/chat/dom.js";
import {
  migrateLegacy,
  loadSelectedModel,
  saveSelectedModel,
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
  syncModelButton,
} from "/static/chat-model-combo.js";
import {
  nagentFeatures,
  feature,
  chatAvailable,
  subscribeFeatures,
  refreshFeatures,
} from "/static/chat/features.js";
import { migrateAllSessionsToServer } from "/static/chat/server-sync.js";
import {
  appendBubble,
  appendError,
  beginStream,
  streamElFor,
  scheduleMarkdownRender,
  applyMarkdown,
  renderModelNotFoundIfApplicable,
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
} from "/static/chat/stream.js";
import {
  activeSessionId,
  deleteSession,
  switchToSession,
  newSession,
  renderSessionList,
  wireChatSidebarOnce,
  wireSessionListEvents,
  currentSessionId,
  initFromStorage,
} from "/static/chat/sessions.js";
import {
  maybeBuildLocationBlock,
  maybeBuildTimezoneBlock,
  wireLocationControlsOnce,
  bootLocationUi,
  refreshAllSettingsUi,
} from "/static/chat/location.js";
import { lsGet, lsSet, lsGetBool, lsGetNum } from "/static/chat/prefs.js";

export {
  ensureServerSessionId,
  refreshServerSessionId,
  getServerSessionId,
} from "/static/chat/server-session.js";
export { readNagentConfig } from "/static/chat/features.js";

initSlashCommands({ sendTyped });

// Wire the cross-module delegate table. Every chat/ module resolves
// these at call time, so load order between them does not matter.
Object.assign(chatRuntime.deps, {
  activeSessionId,
  renderHistory,
  appendBubble,
  appendError,
  beginStream,
  streamElFor,
  scheduleMarkdownRender,
  applyMarkdown,
  renderModelNotFoundIfApplicable,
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
// 6c-3: bubble actions arrive as document CustomEvents dispatched by
// the messages view's single delegated click listener; route them once.
function wireMessageActionsOnce() {
  if (document.__nagentMessageActionsWired) return;
  document.__nagentMessageActionsWired = true;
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

// ---- Agents banner + model picker -------------------------------------------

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

// `loadModels()` reads the model list from the `/api/features` payload
// (`llm_models` / `llm_model_groups`); no separate `/v1/models` request
// from the browser. The `disabled` toggle (hide form, show the
// `#chat-disabled-notice` when the LLM proxy is off) is still owned
// here — that path keys on `feature("llm")` alone.
function loadModels() {
  const chatHeaderEl = document.querySelector(".chat-header");
  const voiceGraphEl = document.querySelector(".voice-graph");
  const chatAdvancedEl = document.querySelector(".chat-advanced");
  const inDiscussionView = chatHeaderEl !== null;
  const llmOn = chatAvailable();
  if (!llmOn) {
    disabledNoticeEl().hidden = false;
    formEl().hidden = true;
    if (inDiscussionView) {
      chatHeaderEl.hidden = true;
      voiceGraphEl.hidden = true;
      chatAdvancedEl.hidden = true;
    }
    store.chat.statusText = "disabled";
    store.chat.statusClass = "status idle";
    modelsLoaded = true;
    return;
  }
  disabledNoticeEl().hidden = true;
  formEl().hidden = false;
  if (inDiscussionView) {
    chatHeaderEl.hidden = false;
    voiceGraphEl.hidden = false;
    chatAdvancedEl.hidden = false;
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
  // 6c-5: the Vue combo (chat-model-combo.js) is the single picker; the
  // hidden `<select>` only carries the option list the combo reads its
  // labels from.
  modelEl().innerHTML = "";
  const flat = [];
  if (groups.every((g) => !Array.isArray(g.models) || g.models.length === 0)) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "(no models)";
    modelEl().appendChild(opt);
    window.__nagentModelCombo?.setGroups([]);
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
      modelEl().appendChild(opt);
      flat.push(fullId);
    }
  }
  const saved = loadSelectedModel();
  if (saved && flat.includes(saved)) {
    modelEl().value = saved;
  }
  window.__nagentModelCombo?.setGroups(groups);
  window.__nagentModelCombo?.sync();
  syncModelButton();
  if (!_modelChangeWired && modelEl().addEventListener) {
    _modelChangeWired = true;
    modelEl().addEventListener("change", () => {
      saveSelectedModel(modelEl().value);
    });
  }
  modelsLoaded = true;
}

// ---- Wire up the form -------------------------------------------------------
//
// `formEl` & co. are accessor functions — every access (read OR write)
// re-queries the DOM, so once auth.js clones the template into
// `#app-root` on `app-shell-mounted`, every later access sees the live
// element.

function wireFormOnce() {
  const form = document.getElementById("chat-form");
  if (!form || form.__nagentWired) return;
  form.__nagentWired = true;
  // 6c-4: the composer is a Vue mount (chat-composer-view.js) — submit,
  // Enter/Escape keys, slash menu and stop are handled there and arrive
  // here as document CustomEvents.
  document.addEventListener("nagent:composer-send", (e) => {
    sendTyped(String(e.detail?.text ?? ""));
  });
  document.addEventListener("nagent:composer-stop", () => stop());
  const exportMenu = document.getElementById("chat-export-menu");
  if (exportMenu) {
    exportMenu.addEventListener("click", (e) => {
      // The menu items are `<button data-format>` (role=menuitem), not
      // anchors — match both so the click actually reaches the exporter.
      const target = e.target.closest("[data-format]");
      if (!target) return;
      e.preventDefault();
      runSessionExport(activeSessionId(), target.dataset.format);
    });
  }
  refreshExportMenuVisibility(activeSessionId());
}
window.addEventListener("app-shell-mounted", wireFormOnce);
wireFormOnce();

function rehydrateAfterMount() {
  const sid = activeSessionId();
  renderSessionList();
  renderHistory(sid);
  Documents.setSessionId(sid);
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
    "chat-lang-select",
    "chat-translate-check",
    "chat-backend-info",
    "voice-graph-discussion",
  ]) {
    const el = document.getElementById(id);
    if (el) el.toggleAttribute("hidden", sttOff);
  }
  // The Discussion language block moved into the chat settings drawer
  // (`#chat-sheet`); `.chat-audio` now wraps only that section, so it
  // hides on its own without taking the TTS section with it.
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
  // A server with neither speech-to-text nor text-to-speech leaves the
  // drawer with nothing to show, so its trigger goes away entirely
  // rather than opening an empty panel.
  const sheetBtn = document.getElementById("chat-settings-btn");
  if (sheetBtn) sheetBtn.toggleAttribute("hidden", sttOff && ttsOff);
  refreshReplayButtonVisibility();

  const exportMenu = document.getElementById("chat-export-menu");
  if (exportMenu) {
    exportMenu.toggleAttribute("hidden", !feature("chat_messages"));
  }
  document.body.classList.toggle(
    "chat-messages-disabled",
    !feature("chat_messages"),
  );
  if (feature("chat_messages") && !migratedToServer) {
    migratedToServer = true;
    migrateAllSessionsToServer().catch((e) => {
      console.warn("chat.js: migrateAllSessionsToServer failed", e);
    });
  }
}

let migratedToServer = false;

subscribeFeatures(applyFeatureGates);
window.addEventListener("app-shell-mounted", rehydrateAfterMount);
rehydrateAfterMount();

document.addEventListener("keydown", (e) => {
  if (globalThis.__nagentMode?.current() !== "discussion") return;
  if (!feature("stt")) return;
  if (e.key !== "D" && e.key !== "d") return;
  if (!e.shiftKey) return;
  if (!e.ctrlKey && !e.metaKey) return;
  if (e.altKey) return;
  e.preventDefault();
  audioCapture?.toggle();
});

// ---- Audio capture (Discussion mode) ---------------------------------------
//
// `AudioCapture` accesses DOM elements in its constructor, and those
// elements live inside `<template id="app-shell-template">` — null at
// module load time. Defer construction to `app-shell-mounted` (dispatched
// by `auth.js` after the template is cloned into `#app-root`). The
// chat-messages-view mount runs earlier on the same event (its script tag
// precedes this one), so `voice-graph-discussion` resolves to the
// Vue-rendered copy of the inline voice-graph bubble.

let audioCapture = null;
function initAudioCaptureOnce() {
  if (audioCapture) return;
  const buttonEl = document.getElementById("chat-record-btn");
  if (!buttonEl) return; // shell not mounted yet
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
      if (text && text.trim()) receiveTranscript(text);
    },
    onError: (code, message) => {
      appendError(`audio ${code}: ${message}`);
    },
    onStatusChange: (text, cls) => {
      chatRuntime.deps.setAudioStatus?.(text, cls);
    },
  });
}
window.addEventListener("app-shell-mounted", initAudioCaptureOnce);
initAudioCaptureOnce();

// ---- TTS replay --------------------------------------------------------------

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

// 6c-3: record-driven replay for committed bubbles (the view's
// MessageActions dispatches `nagent:message-action` with action=replay).
// Playing state lives in `store.chat.replaying` so the button re-renders.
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

bootLocationUi();

window.addEventListener("app-shell-mounted", wireChatSidebarOnce);
wireChatSidebarOnce();
wireSessionListEvents();

window.addEventListener("app-shell-mounted", wireLocationControlsOnce);
wireLocationControlsOnce();

// ---- Boot ------------------------------------------------------------------

migrateLegacy();
initFromStorage();
activeSessionId(); // validates / falls back / creates, updates sidebar

loadAgentsBanner();
Documents.initDocumentsPanel();
Documents.setSessionId(currentSessionId());

document.addEventListener("visibilitychange", () => {
  if (!document.hidden) {
    refreshFeatures();
    loadAgentsBanner();
  }
});

// Mode-toggle abort: when the user clicks the Transcript tab while a
// chat reply is streaming (or a turn is queued behind it), tear the
// work down. Symmetric with `switchToSession` / `newSession`: abort
// the controller, then reset the turn queue. We
// only act on the way *out* of Discussion.
document.addEventListener("modechange", (e) => {
  if (e?.detail?.mode === "discussion") {
    if (!modelsLoaded) loadModels();
    return;
  }
  const inf = chatRuntime.inflight;
  if (inf) inf.controller.abort();
  resetTurnQueue();
});

globalThis.__nagentChat = {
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
  sendNew(text) {
    newSession();
    sendTyped(String(text));
  },
  refreshSettingsUi() {
    refreshAllSettingsUi();
  },
};
