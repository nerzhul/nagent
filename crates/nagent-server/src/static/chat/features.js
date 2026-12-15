const DEFAULT_FEATURES = Object.freeze({
  documents: false,
  llm: false,
  chat: false,
  llm_models: Object.freeze([]),
  llm_provider: null,
  stt: true,
  tts: false,
  agents: false,
  agent_names: Object.freeze([]),
  chat_sessions: false,
  tools: Object.freeze([]),
  voice_embedded: true,
  sandboxes: false,
  skills: false,
  reminders: false,
});
export let nagentFeatures = { ...DEFAULT_FEATURES };
window.__voiceConfig = window.__voiceConfig || {};
export async function refreshVoiceConfig() {
  try {
    const resp = await fetch("/api/voice/token", {
      credentials: "same-origin",
      cache: "no-store",
      headers: { Accept: "application/json" },
    });
    if (!resp.ok) {
      window.__voiceConfig = {};
      return;
    }
    const body = await resp.json();
    if (body && body.voice_embedded) {
      window.__voiceConfig = {};
    } else {
      window.__voiceConfig = {
        wsUrl: body.ws_url || null,
        httpUrl: body.http_url || null,
        token: body.token || null,
        expiresAt: body.expires_at || null,
      };
    }
  } catch (e) {
    window.__voiceConfig = {};
  }
}
const featureListeners = new Set();
export function feature(name) {
  return Boolean(nagentFeatures[name]);
}
export function hasLlmProviders() {
  const groups = nagentFeatures.llm_model_groups;
  if (Array.isArray(groups) && groups.some((g) => Array.isArray(g.models) && g.models.length > 0)) {
    return true;
  }
  return Array.isArray(nagentFeatures.llm_models) && nagentFeatures.llm_models.length > 0;
}
export function chatAvailable() {
  return feature("chat") && hasLlmProviders();
}
export function subscribeFeatures(listener) {
  featureListeners.add(listener);
  return () => featureListeners.delete(listener);
}
export function emitFeatures() {
  for (const l of featureListeners) {
    try { l(nagentFeatures); } catch (e) { console.warn("feature listener threw", e); }
  }
}
let firstFeaturesPromise = null;
export function featuresReady() {
  if (!firstFeaturesPromise) firstFeaturesPromise = refreshFeatures();
  return firstFeaturesPromise;
}
export async function refreshFeatures() {
  void refreshVoiceConfig();
  try {
    const resp = await fetch("/api/features", {
      credentials: "same-origin",
      cache: "no-store",
      headers: { Accept: "application/json" },
    });
    if (!resp.ok) {
      nagentFeatures = { ...DEFAULT_FEATURES };
      emitFeatures();
      return;
    }
    const body = await resp.json();
    nagentFeatures = { ...DEFAULT_FEATURES, ...body };
    emitFeatures();
  } catch (e) {
    console.warn("features: /api/features fetch failed", e);
    nagentFeatures = { ...DEFAULT_FEATURES };
    emitFeatures();
  }
}
export function readNagentConfig() {
  return { documentsEnabled: feature("documents") };
}

Object.defineProperty(window, "__nagentFeatures", {
  get: () => nagentFeatures,
  configurable: true,
});
window.__nagentFeature = feature;
window.__nagentSubscribeFeatures = subscribeFeatures;
