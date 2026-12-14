export function conditionEmoji(code) {
  const map = {
    1000: "\u2600",
    1003: "\u{1F324}",
    1006: "\u2601",
    1009: "\u2601",
    1030: "\u{1F32B}",
    1063: "\u{1F326}",
    1066: "\u{1F328}",
    1069: "\u{1F328}",
    1074: "\u{1F328}",
    1087: "\u26C8",
    1114: "\u{1F328}",
    1117: "\u2744",
    1135: "\u{1F32B}",
    1147: "\u{1F32B}",
    1150: "\u{1F326}",
    1153: "\u{1F326}",
    1168: "\u{1F327}",
    1171: "\u{1F327}",
    1180: "\u{1F326}",
    1183: "\u{1F327}",
    1186: "\u{1F327}",
    1189: "\u{1F327}",
    1192: "\u{1F327}",
    1195: "\u{1F327}",
    1198: "\u{1F327}",
    1201: "\u{1F327}",
    1204: "\u{1F328}",
    1207: "\u{1F328}",
    1208: "\u{1F328}",
    1210: "\u2744",
    1213: "\u2744",
    1216: "\u{1F328}",
    1219: "\u{1F328}",
    1222: "\u{1F328}",
    1225: "\u2744",
    1237: "\u{1F328}",
    1240: "\u{1F326}",
    1243: "\u{1F327}",
    1246: "\u{1F327}",
    1249: "\u{1F328}",
    1252: "\u2744",
    1255: "\u{1F328}",
    1258: "\u{1F328}",
    1261: "\u{1F328}",
    1264: "\u2744",
    1273: "\u26C8",
    1276: "\u26C8",
    1279: "\u26C8",
    1282: "\u26C8",
  };
  return map[code] || "\u{1F321}";
}
export function formatDayShort(dateStr, tz) {
  if (!dateStr) return "";
  const datePart = String(dateStr).slice(0, 10);
  const parts = datePart.split("-");
  if (parts.length !== 3) return datePart;
  const [y, m, d] = parts;
  const isoUtc = `${y}-${m}-${d}T12:00:00Z`;
  const dt = new Date(isoUtc);
  if (isNaN(dt.getTime())) return datePart;
  try {
    return new Intl.DateTimeFormat(undefined, {
      weekday: "short",
      timeZone: tz || undefined,
    }).format(dt);
  } catch (_e) {
    return new Intl.DateTimeFormat(undefined, { weekday: "short" }).format(dt);
  }
}
export function formatLocalTimestamp(localtime) {
  if (!localtime) return "";
  const trimmed = String(localtime).trim();
  const dayLabel = formatDayShort(trimmed);
  const timePart = trimmed.slice(11, 16);
  return timePart ? `${dayLabel} ${timePart}` : dayLabel;
}
export function safeStr(value, fallback = "") {
  return typeof value === "string" ? value : fallback;
}
export function safeNum(value, fallback = 0) {
  const n = typeof value === "number" ? value : Number(value);
  return Number.isFinite(n) ? n : fallback;
}
export function pickWeatherDays(data, mode) {
  const list = Array.isArray(data?.forecast) ? data.forecast : [];
  if (list.length === 0) return [];
  if (mode === "historical") {
    const target = safeStr(data.requested_date);
    return target ? list.filter((d) => safeStr(d.date) === target).slice(0, 1) : list.slice(0, 1);
  }
  if (mode === "forecast") {
    const target = safeStr(data.requested_date);
    if (target) {
      const idx = list.findIndex((d) => safeStr(d.date) === target);
      if (idx >= 0) return list.slice(idx, idx + 3);
    }
    return list.slice(0, 3);
  }
  return list.slice(0, 3);
}
export function detectWeatherMode(data) {
  const requested = safeStr(data?.requested_date);
  if (!requested) return "current";
  const localtime = safeStr(data?.location?.localtime);
  const today = localtime.slice(0, 10);
  if (requested === today) return "current";
  if (requested < today) return "historical";
  return "forecast";
}
export function truncateSummary(s) {
  if (!s) return "";
  const str = String(s);
  return str.length > 120 ? str.slice(0, 117) + "…" : str;
}
export function formatToolDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return null;
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
  const total = Math.round(ms / 1000);
  return `${Math.floor(total / 60)}m ${String(total % 60).padStart(2, "0")}s`;
}
export function detectBrowserTimezone() {
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (typeof tz !== "string" || !tz) return null;
    return tz;
  } catch (_e) {
    return null;
  }
}
export function formatTimezoneMessage(tz, now = new Date()) {
  let offsetLabel;
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: tz,
      timeZoneName: "shortOffset",
    }).formatToParts(now);
    offsetLabel = parts.find((p) => p.type === "timeZoneName")?.value
      || tz;
  } catch (_e) {
    offsetLabel = tz;
  }
  let localTime;
  try {
    localTime = new Intl.DateTimeFormat("sv-SE", {
      timeZone: tz,
      year: "numeric", month: "2-digit", day: "2-digit",
      hour: "2-digit", minute: "2-digit", second: "2-digit",
      weekday: "long",
    }).format(now);
  } catch (_e) {
    localTime = now.toISOString();
  }
  return (
    `The user's local timezone is "${tz}" (${offsetLabel}, current local `
    + `time on the user's device: ${localTime}). Always answer time-related `
    + `questions ("what time is it", "today", "this week", "tonight", ...) in `
    + `this timezone unless the user explicitly names another one. When you `
    + `need an authoritative current time, call get_datetime with `
    + `timezone="${tz}" so the tool's answer matches what the user sees on `
    + `their device. The snapshot above is captured at message-build time `
    + `and may be a few seconds stale by the time you see it.`
  );
}
export function currentSlashToken(input) {
  const value = input.value;
  const caret = input.selectionStart != null ? input.selectionStart : value.length;
  const before = value.slice(0, caret);
  const match = before.match(/(?:^|\s)\/([a-z0-9-_]*)$/);
  if (!match) return null;
  const slashPos = caret - match[1].length - 1;
  return { token: match[1], start: slashPos };
}

export const CHAT_URL_RE = /\bhttps?:\/\/[^\s<>"'`\])}]+/i;
export function detectFirstUrl(text) {
  const m = CHAT_URL_RE.exec(String(text || ""));
  if (!m) return null;
  return m[0].replace(/[.,;:!?]+$/, "");
}
export function safeHostOf(url) {
  try {
    return new URL(url).host || url;
  } catch (_e) {
    return url;
  }
}
export function sanitizeDenyReason(text) {
  const kept = [];
  for (const ch of String(text)) {
    const code = ch.codePointAt(0);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) continue;
    if (ch === "]") continue;
    kept.push(ch);
    if (kept.length >= 500) break;
  }
  return kept.join("");
}
export function extractErrorBodyJson(err) {
  const msg = err && err.message ? String(err.message) : String(err || "");
  const idx = msg.indexOf("{");
  if (idx < 0) return null;
  for (let end = msg.length; end > idx; end--) {
    if (msg[end - 1] !== "}") continue;
    try {
      const v = JSON.parse(msg.slice(idx, end));
      if (v && typeof v === "object") return v;
    } catch (_e) {
      continue;
    }
  }
  return null;
}
export const TOOL_ICON = {
  web_fetch: "\u{1F50E}",
  get_weather: "\u{1F324}",
};
export function toolIcon(name) {
  return TOOL_ICON[name] || "\u{1F6E0}";
}
export function extractCountFromSummary(s) {
  if (!s) return null;
  const m = String(s).match(/(\d+)\s*(?:événements?|events?)/);
  return m ? Number(m[1]) : null;
}
export function formatDate(iso) {
  if (!iso) return "";
  try {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return String(iso);
    return d.toLocaleDateString("fr-FR", {
      day: "2-digit",
      month: "short",
      year: "numeric",
    });
  } catch (_e) {
    return String(iso);
  }
}
export function formatLocal(iso, tz) {
  if (!iso) return "";
  try {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return String(iso);
    const opts = {
      weekday: "short",
      day: "2-digit",
      month: "short",
      year: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    };
    if (tz) opts.timeZone = tz;
    return d.toLocaleString("fr-FR", opts);
  } catch (_e) {
    return String(iso);
  }
}
