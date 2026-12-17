import { syncPlanModeSession } from "/static/chat/plan-mode.js";

export const HISTORY_CAP = 200;
export const TITLE_MAX = 60;
export const DEFAULT_TITLE = "New chat";

export const LOCATION_KEY = "nagent.chat.location";
export const LOCATION_ENABLED_KEY = "nagent.chat.locationEnabled";

export const TIMEZONE_ENABLED_KEY = "nagent.chat.timezoneEnabled";

export const CHAT_MODEL_KEY = "nagent.chat.model";

export const SYSTEM_KEY = "nagent.chat.system";
export const TEMPERATURE_KEY = "nagent.chat.temperature";

const sessionsCache = [];
const historyCache = new Map();
let activeId = "";

export function isValidSession(s) {
  return s && typeof s.id === "string" && typeof s.title === "string"
    && typeof s.createdAt === "number" && typeof s.updatedAt === "number";
}

export function loadSessions() {
  return sessionsCache.slice();
}

export function saveSessions(sessions) {
  sessionsCache.length = 0;
  if (Array.isArray(sessions)) sessionsCache.push(...sessions.filter(isValidSession));
}

export function loadHistory(id) {
  const h = historyCache.get(id);
  return h ? h.slice() : [];
}

export function saveHistory(id, history) {
  historyCache.set(id, (Array.isArray(history) ? history : []).slice(-HISTORY_CAP));
}

export function getActiveId() {
  return activeId;
}

export function setActiveId(id) {
  activeId = id || "";
  syncPlanModeSession(id || "");
}

export function loadSelectedModel() {
  try {
    return globalThis.localStorage.getItem(CHAT_MODEL_KEY) || "";
  } catch (_e) {
    return "";
  }
}

export function saveSelectedModel(id) {
  try {
    if (id) globalThis.localStorage.setItem(CHAT_MODEL_KEY, id);
    else globalThis.localStorage.removeItem(CHAT_MODEL_KEY);
  } catch (_e) {}
}

export function sortedSessions(sessions) {
  return [...sessions].sort((a, b) => b.updatedAt - a.updatedAt);
}

export function newId() {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export function deriveTitle(content) {
  const flat = String(content || "").replace(/\s+/g, " ").trim();
  if (!flat) return DEFAULT_TITLE;
  return flat.length > TITLE_MAX ? flat.slice(0, TITLE_MAX - 1) + "…" : flat;
}

export function createSessionObj(title = DEFAULT_TITLE, id = newId()) {
  const now = Date.now();
  return {
    id,
    title,
    createdAt: now,
    updatedAt: now,
    archived: false,
  };
}

export function persistNewSession(session) {
  if (isValidSession(session)) sessionsCache.push(session);
}

export function touchSession(id) {
  const s = sessionsCache.find((x) => x.id === id);
  if (s) s.updatedAt = Date.now();
}

export function renameSession(id, title) {
  const s = sessionsCache.find((x) => x.id === id);
  if (s) {
    s.title = title;
    s.updatedAt = Date.now();
  }
}

export function setSessionArchived(id, archived) {
  const s = sessionsCache.find((x) => x.id === id);
  if (s) s.archived = !!archived;
}

export function deleteSession(id) {
  historyCache.delete(id);
  const idx = sessionsCache.findIndex((x) => x.id === id);
  if (idx !== -1) sessionsCache.splice(idx, 1);
}

export const sessionListSink = { current: null };

let sessionListSnapshot = null;

export function setSessionListSnapshot(snapshot) {
  sessionListSnapshot = snapshot;
}

export function getSessionListSnapshot() {
  return sessionListSnapshot;
}
