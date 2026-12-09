import {
  LOCATION_KEY,
  LOCATION_ENABLED_KEY,
} from "/static/chat-sessions.js";

export const LOCATION_MESSAGE_MARKER = "User's approximate location:";

function safeStorage() {
  return (typeof globalThis !== "undefined" && globalThis.localStorage)
    ? globalThis.localStorage
    : null;
}

export function loadCachedLocation() {
  const ls = safeStorage();
  if (!ls) return null;
  try {
    const raw = ls.getItem(LOCATION_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return null;
    const { lat, lon, accuracy, timestamp } = parsed;
    if (!Number.isFinite(lat) || !Number.isFinite(lon)) return null;
    if (!Number.isFinite(accuracy) || !Number.isFinite(timestamp)) return null;
    return { lat, lon, accuracy, timestamp };
  } catch (_e) {
    return null;
  }
}

export function saveCachedLocation(loc) {
  const ls = safeStorage();
  if (!ls) return;
  try { ls.setItem(LOCATION_KEY, JSON.stringify(loc)); } catch (_e) {}
}

export function clearCachedLocation() {
  const ls = safeStorage();
  if (!ls) return;
  try { ls.removeItem(LOCATION_KEY); } catch (_e) {}
}

export function loadLocationEnabled() {
  const ls = safeStorage();
  if (!ls) return false;
  try {
    return ls.getItem(LOCATION_ENABLED_KEY) === "true";
  } catch (_e) {
    return false;
  }
}

export function setLocationEnabled(enabled) {
  const ls = safeStorage();
  if (!ls) return;
  try {
    if (enabled) ls.setItem(LOCATION_ENABLED_KEY, "true");
    else ls.removeItem(LOCATION_ENABLED_KEY);
  } catch (_e) {}
}

export function formatLocationMessage(loc, now = Date.now()) {
  const captured = new Date(loc.timestamp).toISOString().replace(/\.\d{3}Z$/, "Z");
  const ageMs = Math.max(0, now - loc.timestamp);
  const ageText = formatRelativeTime(ageMs);

  const lat = loc.lat.toFixed(4);
  const lon = loc.lon.toFixed(4);
  const acc = Math.max(0, Math.round(loc.accuracy));
  return (
    `${LOCATION_MESSAGE_MARKER} lat=${lat}, lon=${lon} (±${acc} m, `
    + `captured ${captured}, ${ageText} ago). `
    + `Treat location-relative queries ("here", "weather", "time", `
    + `"today", "tonight", "near me", ...) as referring to this place `
    + `unless the user explicitly names another location. When calling `
    + `get_weather without a named place, pass the coordinates as `
    + `location='lat,lon' directly.`
  );
}

export function formatRelativeTime(deltaMs) {
  const s = Math.round(deltaMs / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  const h = Math.round(m / 60);
  if (h < 24) return `${h} h`;
  return "1d+";
}

export function getLocation() {
  return new Promise((resolve, reject) => {
    if (typeof navigator === "undefined" || !navigator.geolocation) {
      reject(new Error("geolocation API unavailable"));
      return;
    }
    navigator.geolocation.getCurrentPosition(
      (pos) => {
        const { latitude, longitude, accuracy } = pos.coords;
        resolve({
          lat: latitude,
          lon: longitude,
          accuracy: Number.isFinite(accuracy) ? accuracy : 0,
          timestamp: Date.now(),
        });
      },
      (err) => reject(err),
      { enableHighAccuracy: false, timeout: 10_000, maximumAge: 60_000 },
    );
  });
}
