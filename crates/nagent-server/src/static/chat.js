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
import { chatRuntime } from "/static/store.js";
import { $, lazyEl } from "/static/chat/dom.js";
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
  wireSlashCommands,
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
  wireModelCombo,
  modelOptionsEl,
} from "/static/chat/model-combo.js";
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
  refreshRegenerateButtonVisibility,
  renderHistory,
  syncMessagesDom,
} from "/static/chat/render.js";
import {
  appendToolBubble,
  resolveToolBubble,
  applyRoundPaused,
  clearRoundPaused,
  rehydratePausedState,
  setAssistantToolPending,
  finalizeAssistantForToolResult,
} from "/static/chat/tools.js";
import {
  streamReply,
  sendTyped,
  receiveTranscript,
  stop,
  clearChat,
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
  refreshRegenerateButtonVisibility,
  appendToolBubble,
  resolveToolBubble,
  applyRoundPaused,
  clearRoundPaused,
  rehydratePausedState,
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
// The messages view (chat-messages-view.js) calls this after every
// render so the imperative bubble decorations re-attach.
if (window.__nagentChatMessages) {
  window.__nagentChatMessages.onSync = () => syncMessagesDom();
}

const formEl       = lazyEl("chat-form");
const modelEl      = lazyEl("chat-model");
const disabledNoticeEl = lazyEl("chat-disabled-notice");

let _modelChangeWired = false;
let modelsLoaded = false;

// ---- Agents banner + model picker -------------------------------------------

async function loadAgentsBanner() {
  try {
    const r = await fetch("/v1/agents", { cache: "no-store" });
    if (!r.ok) {
      window.__nagentChatChrome?.setAgents([]);
      return;
    }
    const body = await r.json();
    const agents = Array.isArray(body?.data) ? body.data : [];
    window.__nagentChatChrome?.setAgents(agents.map((a) => a.name));
  } catch {
    window.__nagentChatChrome?.setAgents([]);
  }
}

// `loadModels()` reads the model list from the `/api/features` payload
// (`llm_models` / `llm_model_groups`); no separate `/v1/models` request
// from the browser. The `disabled` toggle (hide form, show the
// `#chat-disabled-notice` when the LLM proxy is off) is still owned
// here — that path keys on `feature("llm")` alone.
function loadModels() {
  const chatHeaderEl = document.querySelector(".chat-header");
  const chatAudioEl = document.querySelector(".chat-audio");
  const voiceGraphEl = document.querySelector(".voice-graph");
  const chatAdvancedEl = document.querySelector(".chat-advanced");
  const inDiscussionView = chatHeaderEl !== null;
  const llmOn = chatAvailable();
  if (!llmOn) {
    disabledNoticeEl.hidden = false;
    formEl.hidden = true;
    if (inDiscussionView) {
      chatHeaderEl.hidden = true;
      chatAudioEl.hidden = true;
      voiceGraphEl.hidden = true;
      chatAdvancedEl.hidden = true;
    }
    window.__nagentChatChrome?.setStatus("disabled", "status idle");
    modelsLoaded = true;
    return;
  }
  disabledNoticeEl.hidden = true;
  formEl.hidden = false;
  if (inDiscussionView) {
    chatHeaderEl.hidden = false;
    chatAudioEl.hidden = false;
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
  modelEl.innerHTML = "";
  const useCombo = !!window.__nagentModelCombo;
  if (modelOptionsEl && !useCombo) modelOptionsEl.innerHTML = "";
  const flat = [];
  if (groups.every((g) => !Array.isArray(g.models) || g.models.length === 0)) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "(no models)";
    modelEl.appendChild(opt);
    if (useCombo) window.__nagentModelCombo.setGroups([]);
    modelsLoaded = true;
    syncModelButton();
    return;
  }
  for (const g of groups) {
    const groupKey = g.provider || "internal";
    if (modelOptionsEl && !useCombo) {
      const gh = document.createElement("li");
      gh.className = `chat-model-group chat-model-group--${g.scope}`;
      gh.dataset.group = groupKey;
      gh.textContent = g.label || groupKey;
      modelOptionsEl.appendChild(gh);
    }
    for (const m of g.models || []) {
      const fullId = m.full_id || m.id || "";
      const opt = document.createElement("option");
      opt.value = fullId;
      opt.textContent = m.id || "(unnamed)";
      modelEl.appendChild(opt);
      flat.push(fullId);
      if (modelOptionsEl && !useCombo) {
        const item = document.createElement("li");
        item.className = "chat-model-option";
        item.dataset.fullId = fullId;
        item.dataset.group = groupKey;
        item.dataset.provider = groupKey;
        item.dataset.providerLabel = g.label || "";
        item.setAttribute("role", "option");
        item.textContent = m.id || "(unnamed)";
        modelOptionsEl.appendChild(item);
      }
    }
  }
  wireModelCombo();
  const saved = loadSelectedModel();
  if (saved && flat.includes(saved)) {
    modelEl.value = saved;
  }
  if (useCombo) {
    window.__nagentModelCombo.setGroups(groups);
    window.__nagentModelCombo.sync();
  }
  syncModelButton();
  if (modelOptionsEl && !useCombo) {
    for (const item of Array.from(modelOptionsEl.querySelectorAll("li.chat-model-option"))) {
      item.classList.toggle("chat-model-option--selected", item.dataset.fullId === modelEl.value);
    }
  }
  if (!_modelChangeWired && modelEl.addEventListener) {
    _modelChangeWired = true;
    modelEl.addEventListener("change", () => {
      saveSelectedModel(modelEl.value);
    });
  }
  modelsLoaded = true;
}

// ---- Wire up the form -------------------------------------------------------
//
// `formEl`, `stopBtn`, etc. are `lazyEl` Proxies — every access
// (read OR write) re-queries the DOM. Pre-mount accesses no-op, so the
// crash that surfaced when the shell moved into `app-shell-mounted`
// is gone: auth.js dispatches that event after cloning the template
// into `#app-root` and every later access sees the live element.

function wireFormOnce() {
  const form = document.getElementById("chat-form");
  if (!form || form.__nagentWired) return;
  form.__nagentWired = true;
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    sendTyped();
  });
  const stopBtnEl = document.getElementById("chat-stop");
  const clearBtnEl = document.getElementById("chat-clear");
  const inputElEl = document.getElementById("chat-input");
  if (stopBtnEl) stopBtnEl.addEventListener("click", () => stop());
  if (clearBtnEl) clearBtnEl.addEventListener("click", () => clearChat());
  if (inputElEl) {
    wireSlashCommands(inputElEl);
    inputElEl.addEventListener("keydown", (e) => {
      // Keyboard model:
      //   Enter           -> send
      //   Ctrl/Cmd+Enter  -> newline (fall through to textarea default)
      //   Shift+Enter     -> newline (fall through to textarea default)
      //   Escape          -> stop an in-flight reply
      //
      // We only `preventDefault` on plain Enter so the newline insertion
      // path stays the browser's default. The `isComposing` guard avoids
      // hijacking Enter while an IME is open — pressing Enter to confirm
      // a CJK candidate must not send the half-typed composition.
      if (e.key === "Enter"
          && !e.shiftKey && !e.ctrlKey && !e.metaKey
          && !e.isComposing) {
        e.preventDefault();
        sendTyped();
      } else if (e.key === "Escape" && chatRuntime.inflight) {
        e.preventDefault();
        stop();
      }
    });
  }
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
// work down. Symmetric with `switchToSession` / `newSession` /
// `clearChat`: abort the controller, then reset the turn queue. We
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
    const input = document.getElementById("chat-input");
    if (input) {
      input.value = text;
      input.focus();
    }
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
