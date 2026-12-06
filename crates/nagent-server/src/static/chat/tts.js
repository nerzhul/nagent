import { $ } from "/static/chat/dom.js";
import { getReplyLanguage } from "/static/preferences.js";
import { feature } from "/static/chat/features.js";
import { store } from "/static/store.js";

export const TTS_LS_ENABLED = "nagent.chat.ttsEnabled";
export const TTS_LS_VOICE_EN = "nagent.chat.tts.voiceEn";
export const TTS_LS_VOICE_FR = "nagent.chat.tts.voiceFr";
export const TTS_LS_SPEED = "nagent.chat.tts.speed";
export const TTS_LS_AUTOPLAY = "nagent.chat.tts.autoplay";
export const TTS_LS_STOPSEND = "nagent.chat.tts.stopOnSend";

export function sanitizeForTts(text) {
  if (!text) return "";
  return text
    .replace(/```[\s\S]*?```/g, " ")
    .replace(/`+([^`]+?)`+/g, "$1")
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\[[^\]]*\]/g, "$1")
    .replace(/^\s{0,3}\[[^\]]+\]:\s+\S+.*$/gm, "")
    .replace(/\*\*([^*\n]+?)\*\*/g, "$1")
    .replace(/__([^_\n]+?)__/g, "$1")
    .replace(/(^|[^*])\*([^*\n]+?)\*(?!\*)/g, "$1$2")
    .replace(/(^|\s)_([^_\n]+?)_(?!\w)/g, "$1$2")
    .replace(/~~([^~\n]+?)~~/g, "$1")
    .replace(/([^\d\s]|^)\*(?=[^\d\s]|$)/g, "$1")
    .replace(/(?<=[^\d\s]|^)\*(?=[^\d\s\s]|$)/g, "")
    .replace(/^\s{0,3}#{1,6}\s+/gm, "")
    .replace(/^\s{0,3}>\s?/gm, "")
    .replace(/^\s{0,3}[-*+]\s+/gm, "")
    .replace(/^\s{0,3}\d+\.\s+/gm, "")
    .replace(/^\s{0,3}[-*_]{3,}\s*$/gm, "")
    .replace(/<\/?[a-zA-Z][^>]*>/g, "")
    .replace(/&(?:amp|lt|gt|quot|apos|nbsp);/g, " ")
    .replace(/[ \t]+$/gm, "");
}

export function getTtsSettings() {
  return {
    enabled: !!$("chat-tts-check")?.checked,
    voiceEn: $("chat-tts-voice-en")?.value || "",
    voiceFr: $("chat-tts-voice-fr")?.value || "",
    speed: parseFloat($("chat-tts-speed")?.value || "1.0") || 1.0,
    autoplay: !!$("chat-tts-autoplay")?.checked,
    stopOnSend: !!$("chat-tts-stop-on-send")?.checked,
  };
}

export function resolveTtsVoice() {
  const s = getTtsSettings();
  const lang = (getReplyLanguage() || "").toLowerCase();
  if (lang === "fr" || lang.startsWith("fr-")) return s.voiceFr;
  return s.voiceEn;
}

export function refreshReplayButtonVisibility() {
  // `/api/features` is authoritative: when it reports `tts: true` the
  // TTS controls are shown. If the voice service is actually down, the
  // request fails at use time and the error is surfaced there.
  // 6c-3: committed bubbles render the replay button from the
  // `store.chat.replayVisible` flag (chat-messages-view.js); the DOM
  // sweep below still covers the imperative streaming island.
  const available = feature("tts");
  store.chat.replayVisible = available;
  document.querySelectorAll(".chat-message-replay").forEach((btn) => {
    btn.hidden = !available;
  });
}
