export const SESSIONS_KEY = "nagent.chat.sessions";
export const ACTIVE_KEY = "nagent.chat.active";
export const HISTORY_PREFIX = "nagent.chat.session.";
export const LEGACY_HISTORY_KEY = "nagent.chat.history";
export const HISTORY_CAP = 200;
export const TITLE_MAX = 60;
export const DEFAULT_TITLE = "New chat";

export const MIGRATED_PREFIX = "nagent.chat.migrated.";

export function migratedKey(id) {
  return MIGRATED_PREFIX + id;
}

export const LOCATION_KEY = "nagent.chat.location";
export const LOCATION_ENABLED_KEY = "nagent.chat.locationEnabled";

export const TIMEZONE_ENABLED_KEY = "nagent.chat.timezoneEnabled";

export const CHAT_MODEL_KEY = "nagent.chat.model";

export const SYSTEM_KEY = "nagent.chat.system";
export const TEMPERATURE_KEY = "nagent.chat.temperature";

export function historyKey(id) {
  return HISTORY_PREFIX + id;
}

export function isMigrated(id) {
  try {
    return globalThis.localStorage.getItem(migratedKey(id)) === "1";
  } catch (_e) {
    return false;
  }
}

export function markMigrated(id) {
  try {
    globalThis.localStorage.setItem(migratedKey(id), "1");
  } catch (_e) {}
}

export function isValidSession(s) {
  return s && typeof s.id === "string" && typeof s.title === "string"
    && typeof s.createdAt === "number" && typeof s.updatedAt === "number";
}

export function loadSessions() {
  try {
    const raw = globalThis.localStorage.getItem(SESSIONS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter(isValidSession) : [];
  } catch (_e) {
    return [];
  }
}

export function saveSessions(sessions) {
  try {
    globalThis.localStorage.setItem(SESSIONS_KEY, JSON.stringify(sessions));
  } catch (_e) {}
}

export function loadHistory(id) {
  try {
    const raw = globalThis.localStorage.getItem(historyKey(id));
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch (_e) {
    return [];
  }
}

export function saveHistory(id, history) {
  try {
    const trimmed = history.slice(-HISTORY_CAP);
    globalThis.localStorage.setItem(historyKey(id), JSON.stringify(trimmed));
  } catch (_e) {}
}

export function getActiveId() {
  try {
    return globalThis.localStorage.getItem(ACTIVE_KEY) || "";
  } catch (_e) {
    return "";
  }
}

export function setActiveId(id) {
  try {
    if (id) globalThis.localStorage.setItem(ACTIVE_KEY, id);
    else globalThis.localStorage.removeItem(ACTIVE_KEY);
  } catch (_e) {}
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

export function createSessionObj(title = DEFAULT_TITLE) {
  const now = Date.now();
  return {
    id: newId(),
    title,
    createdAt: now,
    updatedAt: now,
  };
}

export function persistNewSession(session) {
  const sessions = loadSessions();
  sessions.push(session);
  saveSessions(sessions);
}

export function migrateLegacy() {
  if (loadSessions().length > 0) return null;
  let legacy;
  try {
    const raw = globalThis.localStorage.getItem(LEGACY_HISTORY_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed) || parsed.length === 0) {
      globalThis.localStorage.removeItem(LEGACY_HISTORY_KEY);
      return null;
    }
    legacy = parsed;
  } catch (_e) {
    try { globalThis.localStorage.removeItem(LEGACY_HISTORY_KEY); } catch (_e2) {}
    return null;
  }

  const firstUser = legacy.find((m) => m && m.role === "user");
  const session = createSessionObj(firstUser ? deriveTitle(firstUser.content) : DEFAULT_TITLE);
  saveHistory(session.id, legacy);
  persistNewSession(session);
  setActiveId(session.id);
  try { globalThis.localStorage.removeItem(LEGACY_HISTORY_KEY); } catch (_e) {}
  return session;
}

export function touchSession(id) {
  const sessions = loadSessions();
  const idx = sessions.findIndex((s) => s.id === id);
  if (idx === -1) return;
  sessions[idx].updatedAt = Date.now();
  saveSessions(sessions);
}

export function renameSession(id, title) {
  const sessions = loadSessions();
  const idx = sessions.findIndex((s) => s.id === id);
  if (idx === -1) return;
  sessions[idx].title = title;
  sessions[idx].updatedAt = Date.now();
  saveSessions(sessions);
}

export function deleteSession(id) {
  try { globalThis.localStorage.removeItem(historyKey(id)); } catch (_e) {}
  const sessions = loadSessions().filter((s) => s.id !== id);
  saveSessions(sessions);
}
