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
const ICON_SVG_OPEN =
  '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" '
  + 'stroke="currentColor" stroke-width="1.3" stroke-linecap="round" '
  + 'stroke-linejoin="round" aria-hidden="true">';
const ICON_SVG_CLOSE = "</svg>";
export const TOOL_ICON_SVG = {
  local_read_file:
    ICON_SVG_OPEN
    + '<rect x="3.4" y="1.9" width="9.2" height="12.2" rx="1.3"/>'
    + '<line x1="5.6" y1="5.4" x2="10.4" y2="5.4"/>'
    + '<line x1="5.6" y1="7.8" x2="10.4" y2="7.8"/>'
    + '<line x1="5.6" y1="10.2" x2="8.4" y2="10.2"/>'
    + ICON_SVG_CLOSE,
  local_write_file:
    ICON_SVG_OPEN
    + '<rect x="3.4" y="1.9" width="9.2" height="12.2" rx="1.3"/>'
    + '<line x1="5.6" y1="6" x2="10.4" y2="6"/>'
    + '<line x1="5.6" y1="8.6" x2="8.4" y2="8.6"/>'
    + '<path d="M9.2 12.6l4-4"/>'
    + ICON_SVG_CLOSE,
  local_grep:
    ICON_SVG_OPEN
    + '<circle cx="7" cy="7" r="4"/>'
    + '<line x1="10" y1="10" x2="13.5" y2="13.5"/>'
    + '<line x1="5.2" y1="6" x2="8.8" y2="6"/>'
    + '<line x1="5.2" y1="8.2" x2="8.8" y2="8.2"/>'
    + ICON_SVG_CLOSE,
  local_find_file:
    ICON_SVG_OPEN
    + '<circle cx="7" cy="7" r="4"/>'
    + '<line x1="10" y1="10" x2="13.5" y2="13.5"/>'
    + ICON_SVG_CLOSE,
  local_list_files:
    ICON_SVG_OPEN
    + '<line x1="6" y1="4" x2="13" y2="4"/>'
    + '<line x1="6" y1="8" x2="13" y2="8"/>'
    + '<line x1="6" y1="12" x2="13" y2="12"/>'
    + '<circle cx="3.2" cy="4" r="0.9" fill="currentColor" stroke="none"/>'
    + '<circle cx="3.2" cy="8" r="0.9" fill="currentColor" stroke="none"/>'
    + '<circle cx="3.2" cy="12" r="0.9" fill="currentColor" stroke="none"/>'
    + ICON_SVG_CLOSE,
  local_exec:
    ICON_SVG_OPEN
    + '<rect x="1.9" y="2.6" width="12.2" height="10.8" rx="1.4"/>'
    + '<path d="M4.6 6l2.4 2-2.4 2"/>'
    + '<line x1="8.4" y1="10.2" x2="11.4" y2="10.2"/>'
    + ICON_SVG_CLOSE,
  search_tools:
    ICON_SVG_OPEN
    + '<circle cx="7" cy="7" r="4"/>'
    + '<line x1="10" y1="10" x2="13.5" y2="13.5"/>'
    + ICON_SVG_CLOSE,
  web_fetch:
    ICON_SVG_OPEN
    + '<circle cx="8" cy="8" r="5.6"/>'
    + '<line x1="2.4" y1="8" x2="13.6" y2="8"/>'
    + '<path d="M8 2.4c1.8 1.6 2.7 3.5 2.7 5.6S9.8 12 8 13.6C6.2 12 5.3 10.1 5.3 8S6.2 4 8 2.4z"/>'
    + ICON_SVG_CLOSE,
};
export function toolIconSvg(name) {
  return TOOL_ICON_SVG[name] || null;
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

export function webFetchCitation(args, content) {
  const argUrl = args && typeof args === "object" ? safeStr(args.url) : "";
  let parsed = null;
  try {
    const v = JSON.parse(String(content ?? ""));
    if (v && typeof v === "object") parsed = v;
  } catch (_e) {
    parsed = null;
  }
  const url = safeStr(parsed && parsed.final_url)
    || safeStr(parsed && parsed.url)
    || argUrl;
  if (!url) return null;
  let parsedUrl;
  try {
    parsedUrl = new URL(url);
  } catch (_e) {
    return null;
  }
  if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") return null;
  const title = safeStr(parsed && parsed.title) || safeHostOf(url) || url;
  return { url: parsedUrl.href, title };
}
