export function lsGet(key) {
  try { return localStorage.getItem(key); } catch (_) { return null; }
}
export function lsSet(key, value) {
  try { localStorage.setItem(key, value); } catch (_) { return; }
}
export function lsRemove(key) {
  try { localStorage.removeItem(key); } catch (_) { return; }
}
export function lsGetSession(key, sessionId) {
  if (!sessionId) return null;
  return lsGet(`${key}.${sessionId}`);
}
export function lsSetSession(key, sessionId, value) {
  if (!sessionId) return;
  lsSet(`${key}.${sessionId}`, value);
}
export function lsRemoveSession(key, sessionId) {
  if (!sessionId) return;
  lsRemove(`${key}.${sessionId}`);
}
export function lsGetBool(key, fallback) {
  const v = lsGet(key);
  if (v === null) return fallback;
  return v === "1" || v === "true";
}
export function lsGetNum(key, fallback) {
  const v = lsGet(key);
  if (v === null || v === "") return fallback;
  const n = parseFloat(v);
  return Number.isFinite(n) ? n : fallback;
}

export function getPinnedMessages(sessionId) {
  if (!sessionId) return [];
  const raw = lsGet(`nagent.chat.pins.${sessionId}`);
  try {
    const parsed = JSON.parse(raw || "[]");
    return Array.isArray(parsed) ? parsed.filter((id) => typeof id === "string") : [];
  } catch (_) {
    return [];
  }
}

export function togglePinnedMessage(sessionId, messageId) {
  if (!sessionId || !messageId) return [];
  const pins = getPinnedMessages(sessionId);
  const idx = pins.indexOf(messageId);
  if (idx >= 0) pins.splice(idx, 1);
  else pins.push(messageId);
  lsSet(`nagent.chat.pins.${sessionId}`, JSON.stringify(pins));
  return pins;
}

export function getPushToTalkMode() {
  const mode = lsGet("nagent.chat.pttMode");
  return mode === "hold" ? "hold" : "click";
}

export function setPushToTalkMode(mode) {
  lsSet("nagent.chat.pttMode", mode === "hold" ? "hold" : "click");
}
