// nagent — Discussion mode chat UI.
//
// Streams tokens from `/v1/chat/completions` (proxied to Ollama or any
// OpenAI-compatible endpoint). History is kept in `localStorage` only;
// no server-side session is involved.
//
// Sessions:
//   Multiple independent chat threads are supported, each with its own
//   message history. The persistence model is still localStorage — the
//   previous single-history layout (`nagent.chat.history`) is migrated
//   on first boot into a single legacy session, after which every
//   session lives under its own key. See the `SessionStore` block for
//   the exact layout and the `migrateLegacy()` routine for the upgrade
//   path. The wire format sent to the LLM is unchanged: only the
//   per-session message list is in scope at any given time.
//
// Audio in Discussion mode:
//   A second `AudioCapture` instance is created alongside the chat UI.
//   When the user clicks Record, FinalTranscripts are routed as user
//   turns (same path as typed messages) and the assistant reply streams
//   in automatically. The audio pipeline is fully independent from
//   Transcript mode: each mode has its own `AudioCapture` (its own WS,
//   its own recording state). The underlying MicVAD instance is shared
//   so we do not load the Silero model twice.
//
//   As soon as a transcript has been routed into a request, the audio
//   session is torn down (`audioCapture.stop()`). There is no point
//   keeping the mic open while the LLM responds — the user has to
//   click Record again to send a follow-up voice turn, by design.
//   This differs from Transcript mode, where the recording stays
//   open across many utterances until the inactivity watchdog
//   (toggleable via `#inactivity-check`) decides the user is done.
//
// Concurrency:
//   User turns (typed or transcribed) go through a single Promise
//   queue so two replies can never stream at the same time. A new
//   `send()` or transcript arrival while a reply is in flight simply
//   waits for the current reply to finish. Switching sessions aborts
//   the in-flight reply and resets the queue so queued turns from a
//   previous session never bleed into the new one.

import { AudioCapture } from "/static/audio.js";
import { NagentTts } from "/static/tts.js";
import { preselectFromBrowser } from "/static/lang-preselect.js";
import * as Documents from "/static/documents.js";
import {
  DEFAULT_TITLE,
  TITLE_MAX,
  TIMEZONE_ENABLED_KEY,
  createSessionObj,
  deleteSession as storeDeleteSession,
  deriveTitle,
  getActiveId,
  historyKey,
  isMigrated,
  loadHistory,
  loadSelectedModel,
  loadSessions,
  markMigrated,
  migrateLegacy,
  persistNewSession,
  renameSession,
  saveHistory,
  saveSelectedModel,
  setActiveId,
  sortedSessions,
  touchSession,
} from "/static/chat-sessions.js";
import {
  formatMarkdown as exportFormatMarkdown,
  formatJson as exportFormatJson,
  formatHtml as exportFormatHtml,
  downloadBlob as exportDownloadBlob,
  filenameFor as exportFilenameFor,
} from "/static/chat-export.js";
import {
  clearCachedLocation,
  formatLocationMessage,
  formatRelativeTime,
  getLocation,
  loadCachedLocation,
  loadLocationEnabled,
  saveCachedLocation,
  setLocationEnabled,
} from "/static/geolocation.js";
import { computeForkPrefix, toWireMessages } from "/static/chat-fork-core.js";
import {
  currentFlags as acquireCurrentPreferenceFlags,
  getMemoryEnabled,
  getReplyLanguage,
  getSystem as acquireSystemPreference,
  getTemperature as acquireTemperaturePreference,
  loadFromServer as loadPreferencesFromServer,
  saveToServer as savePreferencesToServer,
  defaults as preferenceDefaults,
} from "/static/preferences.js";

// ---- Chat session id (server-minted) ---------------------------------------
//
// The `X-Chat-Session-Id` header sent on every `/v1/*` request
// was previously client-controlled (the browser minted a UUID
// v4 in `chat-sessions.js`). The audit flagged that: a
// logged-in user could send any UUID and reach another user's
// docs if the value was leaked. The server now mints the id via
// `POST /v1/chat/session`; we cache the returned value in
// localStorage and re-mint on a 403 (binding lost — e.g. logout
// from another tab).
const SERVER_SESSION_STORAGE_KEY = "nagent.chat.serverSessionId";
let serverSessionId = "";
let serverSessionPromise = null;

async function ensureServerSessionId() {
  if (serverSessionId) return serverSessionId;
  if (serverSessionPromise) return serverSessionPromise;
  serverSessionPromise = (async () => {
    try {
      const rawCached = localStorage.getItem(SERVER_SESSION_STORAGE_KEY);
      if (rawCached) serverSessionId = rawCached;
      if (serverSessionId) return serverSessionId;
      const resp = await fetch("/v1/chat/session", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: "{}",
      });
      if (!resp.ok) {
        // 404 / 405 = endpoint not mounted (e.g. a build with
        // `chat_sessions` disabled). Treat silently — the chat
        // session id is only useful for documents scoping, so a
        // missing endpoint just means the scoping is off. We
        // still fall back to "" which makes `X-Chat-Session-Id:
        // ` (empty header) harmless on the server side.
        if (resp.status !== 404 && resp.status !== 405) {
          console.warn(
            "chat.js: POST /v1/chat/session failed",
            resp.status,
            resp.statusText
          );
        }
        return "";
      }
      const body = await resp.json();
      if (!body || typeof body.id !== "string") {
        console.warn("chat.js: POST /v1/chat/session returned no id");
        return "";
      }
      serverSessionId = body.id;
      try {
        localStorage.setItem(SERVER_SESSION_STORAGE_KEY, serverSessionId);
      } catch (e) {
        // localStorage can throw under quota pressure; the
        // session id is still cached in-memory for this page
        // load so we keep working.
        console.warn("chat.js: localStorage.setItem failed", e);
      }
      return serverSessionId;
    } catch (e) {
      console.warn("chat.js: POST /v1/chat/session network error", e);
      return "";
    } finally {
      serverSessionPromise = null;
    }
  })();
  return serverSessionPromise;
}

async function refreshServerSessionId() {
  serverSessionId = "";
  try {
    localStorage.removeItem(SERVER_SESSION_STORAGE_KEY);
  } catch (e) {
    /* ignore */
  }
  return ensureServerSessionId();
}

async function getServerSessionId() {
  if (serverSessionId) return serverSessionId;
  return ensureServerSessionId();
}

export {
  ensureServerSessionId,
  refreshServerSessionId,
  getServerSessionId,
};

// ---- Session storage -------------------------------------------------------
//
// The localStorage layout and the per-session helpers live in
// `chat-sessions.js` (extracted so they can be unit-tested without a
// DOM). This file owns the UI side: the sidebar rendering, the
// session lifecycle (new / switch / delete), and the binding between
// streamed turns and the session they belong to.
//
// Three localStorage keys cooperate to keep the multi-session state:
//
//   nagent.chat.sessions          -> JSON array of session descriptors
//                                   [{ id, title, createdAt, updatedAt }]
//                                   sorted by `updatedAt` descending so
//                                   the sidebar can render in MRU order
//                                   without re-sorting.
//   nagent.chat.active            -> the active session id (string).
//   nagent.chat.session.<id>      -> JSON array of message records for
//                                   that session, the same shape the
//                                   single-history layout used
//                                   ({ role, content, ts, model }).
//
// The previous layout stored the whole message list under
// `nagent.chat.history`. `migrateLegacy()` wraps that list into a
// single session on first boot and removes the old key, so a reload
// from an older build keeps the user's conversation.

// ---- Markdown rendering ----------------------------------------------------
//
// The LLM replies arrive as a token stream, but the user expects nicely
// formatted output (lists, code blocks, bold, etc.) by the time the
// reply is done. We parse the accumulated text with `marked` and
// sanitize the resulting HTML with `DOMPurify` before assigning it to
// the bubble's `innerHTML`. Both libraries are vendored under
// `static/vendor/` and exposed as globals by index.html, so we use the
// globals directly instead of importing (they ship as classic scripts,
// not ES modules).
//
// Streaming UX: re-parsing and re-sanitizing the full accumulated text
// on every token would be wasteful and could cause visible flicker if
// partial markdown is re-rendered into slightly different shapes. We
// coalesce updates via `requestAnimationFrame` so each animation frame
// sees at most one render, and we schedule the next frame lazily —
// tokens arriving faster than 60 fps only produce one render per frame
// anyway.
//
// User bubbles and error bubbles stay as plain `textContent`: we never
// render user input as markdown (to avoid confusing the user about what
// is "trusted"), and error messages are developer-facing text that
// shouldn't be parsed as markdown.

// Probe the vendor scripts once at module load. They are classic
// `<script>` tags in `<head>` that run before any `<body>` content, so
// this check is normally true — but a partial deploy / CDN failure /
// strict CSP could leave them undefined. `renderMarkdown` then degrades
// to a manually-escaped plain-text render instead of crashing the
// chat on the first reply.
const MARKDOWN_AVAILABLE =
  typeof window.marked?.parse === "function"
  && typeof window.DOMPurify?.sanitize === "function";

// KaTeX auto-render is loaded as a `defer` script in `<head>`. The
// `renderMathInElement` helper walks a DOM subtree and rewrites every
// `$...$`, `$$...$$`, `\(...\)`, `\[...\]` block into a KaTeX span.
// We probe at module load the same way we do for marked/DOMPurify —
// when the math bundle fails to load (or while it is still in flight
// on a slow connection), the markdown source falls through verbatim
// instead of throwing.
const KATEX_AVAILABLE =
  typeof window.renderMathInElement === "function";

// Delimiters matched by `renderMathInElement`. We keep the default
// set: `$$…$$` and `\[…\]` for display math, `$…$` and `\(…\)` for
// inline. `left: true` lets `\left( … \right)` auto-size braces.
const KATEX_RENDER_OPTIONS = {
  delimiters: [
    { left: "$$", right: "$$", display: true },
    { left: "$",  right: "$",  display: false },
    { left: "\\(", right: "\\)", display: false },
    { left: "\\[", right: "\\]", display: true },
  ],
  throwOnError: false, // bad LaTeX renders as red source, doesn't break the bubble
};

// Minimal HTML escaper used only when the vendor libraries fail to
// load. We intentionally never interpolate user-controlled strings
// into the DOM via `innerHTML` outside of `renderMarkdown`, so this
// only ever sees the LLM's own output — but escaping it anyway keeps
// the degraded path safe by construction.
function escapeHtml(text) {
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

// `\[ \]` → `\[\]` shorthand used by `normalizeMathDelimiters` below.
// Kept in one place so both regexes stay in sync if we ever extend
// the rule.
const LATEX_CMD = /\\[a-zA-Z]+/;

// Rewrite `[ ... ]` blocks that contain LaTeX commands into `\[...\]`,
// the delimiter KaTeX's auto-render recognizes for display math.
//
// The chat model sometimes wraps display math in single brackets
// (probably confusing the LaTeX bracket pair `\[...\]` with markdown
// link syntax `[text](url)`) and produces output like:
//
//     [
//     \text{foo} = \frac{a}{b}
//     ]
//
// Marked has no math support, so it leaves the brackets in place —
// KaTeX then has nothing to match against and the LaTeX source
// renders as plain text. This pre-pass detects `[ ... ]` whose inner
// content contains at least one `\command` and rewrites it to
// `\[...\]`. The check on the inner content keeps real markdown links
// like `[label](url)` untouched (their inner content has no
// backslash) and avoids eating arbitrary bracketed prose.
function normalizeMathDelimiters(text) {
  // Both regexes below include a `(?!\s*\()` lookahead on the closing
  // `]` so we don't eat the bracket pair of a real markdown link like
  // `[\frac{a}{b}](https://example.com)` — the lookahead sees the `(`
  // right after the `]` and refuses to rewrite.
  //
  // The single-line regex also carries a `(?<!\\)` lookbehind so it
  // does not re-process the output of the multi-line regex (the
  // multi-line pass leaves `\[...\]` blocks behind; the lookbehind
  // sees the leading `\` and skips them).
  //
  // Multi-line: `[\n ... \n]` (with optional surrounding whitespace)
  // — the format the LLM in this thread actually emits.
  text = text.replace(
    /\[\s*\n([\s\S]*?)\n\s*\](?!\s*\()/g,
    (m, inner) => {
      if (!LATEX_CMD.test(inner)) return m;
      return `\\[\n${inner}\n\\]`;
    },
  );
  // Single-line: `[\frac{a}{b}]` — defensive, in case a future model
  // drops the newlines. Only matches when the inner starts with a
  // backslash command so plain markdown links `[label](url)` are left
  // alone (their inner never starts with `\`). The lookbehind skips
  // blocks already wrapped by the multi-line pass above.
  text = text.replace(/(?<!\\)\[(\s*\\[a-zA-Z][\s\S]*?)\](?!\s*\()/g, (m, inner) =>
    `\\[${inner}\\]`,
  );
  return text;
}

// ---- Weather widget helpers ------------------------------------------------
//
// `get_weather` returns a rich JSON blob (see weather_agent.rs:349-440) that
// the chat would otherwise render as a long prose paragraph. We build a
// compact "hero + 3-day strip" card out of that JSON instead. Helpers live
// near the other rendering primitives so the live stream (`resolveToolBubble`)
// and the session-rehydration path (`renderHistory`) can share them.

// Map the upstream WeatherAPI `condition.code` integers to a small emoji
// set. Unknown codes fall back to the thermometer glyph so the card still
// renders cleanly for codes the upstream adds later. Pure function, no
// side effects, no DOM access — candidate first target for a JS test
// harness if the repo ever adopts one.
function conditionEmoji(code) {
  const map = {
    1000: "\u2600",  // ☀️ Clear / Sunny
    1003: "\u{1F324}", // 🌤️ Partly cloudy
    1006: "\u2601",  // ☁️ Cloudy
    1009: "\u2601",  // ☁️ Overcast
    1030: "\u{1F32B}", // 🌫 Mist
    1063: "\u{1F326}", // 🌦 Patchy rain
    1066: "\u{1F328}", // 🌨 Patchy snow
    1069: "\u{1F328}", // 🌨 Patchy sleet
    1074: "\u{1F328}", // 🌨 Patchy freezing drizzle
    1087: "\u26C8",  // ⛈ Thundery outbreaks
    1114: "\u{1F328}", // 🌨 Blowing snow
    1117: "\u2744",  // ❄️ Blizzard
    1135: "\u{1F32B}", // 🌫 Fog
    1147: "\u{1F32B}", // 🌫 Freezing fog
    1150: "\u{1F326}", // 🌦 Patchy light drizzle
    1153: "\u{1F326}", // 🌦 Light drizzle
    1168: "\u{1F327}", // 🌧 Freezing drizzle
    1171: "\u{1F327}", // 🌧 Heavy freezing drizzle
    1180: "\u{1F326}", // 🌦 Patchy light rain
    1183: "\u{1F327}", // 🌧 Light rain
    1186: "\u{1F327}", // 🌧 Moderate rain at times
    1189: "\u{1F327}", // 🌧 Moderate rain
    1192: "\u{1F327}", // 🌧 Heavy rain at times
    1195: "\u{1F327}", // 🌧 Heavy rain
    1198: "\u{1F327}", // 🌧 Light freezing rain
    1201: "\u{1F327}", // 🌧 Moderate / heavy freezing rain
    1204: "\u{1F328}", // 🌨 Light sleet
    1207: "\u{1F328}", // 🌨 Moderate / heavy sleet
    1208: "\u{1F328}", // 🌨 Light freezing drizzle
    1210: "\u2744",  // ❄️ Patchy light snow
    1213: "\u2744",  // ❄️ Light snow
    1216: "\u{1F328}", // 🌨 Patchy moderate snow
    1219: "\u{1F328}", // 🌨 Moderate snow
    1222: "\u{1F328}", // 🌨 Patchy heavy snow
    1225: "\u2744",  // ❄️ Heavy snow
    1237: "\u{1F328}", // 🌨 Ice pellets
    1240: "\u{1F326}", // 🌦 Light rain shower
    1243: "\u{1F327}", // 🌧 Rain shower
    1246: "\u{1F327}", // 🌧 Torrential rain shower
    1249: "\u{1F328}", // 🌨 Light sleet showers
    1252: "\u2744",  // ❄️ Light snow showers
    1255: "\u{1F328}", // 🌨 Snow showers
    1258: "\u{1F328}", // 🌨 Heavy snow showers
    1261: "\u{1F328}", // 🌨 Light ice pellet showers
    1264: "\u2744",  // ❄️ Moderate / heavy ice pellet showers
    1273: "\u26C8",  // ⛈ Light rain with thunder
    1276: "\u26C8",  // ⛈ Rain with thunder
    1279: "\u26C8",  // ⛈ Snow with thunder
    1282: "\u26C8",  // ⛈ Heavy thunderstorms
  };
  return map[code] || "\u{1F321}"; // 🌡 fallback for unknown codes
}

// Format a YYYY-MM-DD date string as a short weekday label ("Wed") in the
// location's timezone. Returns the input unchanged when parsing fails so
// the rest of the widget keeps rendering even on a malformed date.
function formatDayShort(dateStr, tz) {
  if (!dateStr) return "";
  // `YYYY-MM-DD HH:MM` parses as local-time; appending `T00:00:00` and a
  // timezone would let `Intl.DateTimeFormat` give us the right weekday
  // even when the user's browser is in a different zone. Strip any time
  // component first.
  const datePart = String(dateStr).slice(0, 10);
  const parts = datePart.split("-");
  if (parts.length !== 3) return datePart;
  const [y, m, d] = parts;
  const isoUtc = `${y}-${m}-${d}T12:00:00Z`; // noon avoids DST flips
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

// Format `localtime` ("YYYY-MM-DD HH:MM" in the location's tz) as
// "Tue 26 Sep 14:00" — a compact header that fits both on desktop and on
// narrow viewports.
function formatLocalTimestamp(localtime) {
  if (!localtime) return "";
  const trimmed = String(localtime).trim();
  const dayLabel = formatDayShort(trimmed);
  // Keep just the HH:MM portion of the time-of-day field for the as-of line.
  const timePart = trimmed.slice(11, 16);
  return timePart ? `${dayLabel} ${timePart}` : dayLabel;
}

// Read a string field off an arbitrary object/JSON value. `data.current`
// and `data.forecast[].date` are wrapped defensively so a partial or
// schema-drift payload doesn't throw the stream into a crash loop.
function safeStr(value, fallback = "") {
  return typeof value === "string" ? value : fallback;
}
function safeNum(value, fallback = 0) {
  const n = typeof value === "number" ? value : Number(value);
  return Number.isFinite(n) ? n : fallback;
}

// Pick the three forecast days to display. Current mode = today's slice
// plus the next two (the agent already returns forecast[0..N] in source
// order). Forecast mode with an explicit `requested_date` finds the
// matching slice and returns it plus the next two (or fewer if the
// forecast is shorter). Historical mode with `requested_date` returns
// just the matching single day so the card header can read "On …".
function pickWeatherDays(data, mode) {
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
  // current mode — first three entries (today, tomorrow, day after).
  return list.slice(0, 3);
}

// Inspect `requested_date` / `location.localtime` to decide which mode
// the query fell into. The agent only emits `requested_date` for the
// SingleDate arm of `Mode` (weather_agent.rs:432-437), so absence implies
// a current-snapshot query.
function detectWeatherMode(data) {
  const requested = safeStr(data?.requested_date);
  if (!requested) return "current";
  const localtime = safeStr(data?.location?.localtime);
  const today = localtime.slice(0, 10);
  if (requested === today) return "current";
  // Distinguishing past from future is cheaper than sorting: compare
  // the YYYY-MM-DD strings lexicographically (ISO format sorts cleanly).
  if (requested < today) return "historical";
  return "forecast";
}

function renderMarkdown(text) {
  if (!text) return "";
  if (!MARKDOWN_AVAILABLE) {
    // Vendor scripts failed to load (404, blocked, parse error). Fall
    // back to a manually-escaped, plain-text render rather than
    // throwing on the first reply. The user still sees the reply, just
    // without markdown formatting. Math normalization still runs so a
    // future vendor reload benefits from a clean source — the result
    // is just plain text but consistent.
    const normalized = normalizeMathDelimiters(text);
    return escapeHtml(normalized).replace(/\n/g, "<br>");
  }
  // Rewrite `[ ... ]`-wrapped LaTeX into `\[...\]` so KaTeX has
  // delimiters to match. See `normalizeMathDelimiters` for the
  // exact rules. The marked call below runs after this rewrite.
  const normalized = normalizeMathDelimiters(text);
  // marked.parse returns an HTML string when called with a string input.
  // `breaks: true` makes single newlines become `<br>` (LLMs often
  // break lines without blank lines). `gfm: true` (default) enables
  // GitHub-flavored features: tables, task lists, fenced code blocks.
  const raw = window.marked.parse(normalized, { breaks: true, gfm: true });
  return window.DOMPurify.sanitize(raw, {
    // Anchor tags get forced-open in a new tab so a chat reply can't
    // navigate the nagent UI away. DOMPurify honors `ADD_ATTR` for the
    // `target` and `rel` we add below; everything else stays at the
    // default-deny baseline.
    ADD_ATTR: ["target", "rel"],
  });
}

// Patch every <a> inside the bubble so it opens in a new tab with
// `rel="noopener noreferrer"`. We do this after DOMPurify because
// DOMPurify would strip `target`/`rel` from otherwise unsafe URLs —
// the post-pass keeps the sanitization guarantee but adds safe-link
// behavior for the ones DOMPurify kept.
function decorateSafeLinks(root) {
  const links = root.querySelectorAll("a[href]");
  for (const a of links) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
}

// Run KaTeX's auto-render over the bubble to convert `$…$`, `$$…$$`,
// `\(…\)`, `\[…\]` blocks into rendered math. KaTeX edits the DOM
// in-place (replacing the source text with a `<span class="katex">`)
// so we don't need to track the previous render — calling it again
// on the same subtree is a no-op because the math delimiters are
// gone after the first pass.
function renderMath(root) {
  if (!KATEX_AVAILABLE) return;
  try {
    window.renderMathInElement(root, KATEX_RENDER_OPTIONS);
  } catch (e) {
    // `throwOnError: false` already swallows LaTeX syntax errors, so
    // anything that lands here is a real bug in our call (or in the
    // library). Log it once and keep the bubble functional rather
    // than tearing down the stream on a transient failure.
    console.warn("KaTeX render failed:", e);
  }
}

const HLJS_AVAILABLE = typeof window.hljs?.highlightElement === "function";

function decorateCodeBlocks(root) {
  if (!root || typeof root.querySelectorAll !== "function") return;
  for (const pre of root.querySelectorAll("pre")) {
    if (pre.querySelector(":scope > .code-copy-btn")) continue;
    const code = pre.querySelector(":scope > code");
    if (code && HLJS_AVAILABLE) {
      const langMatch = /(?:^|\s)language-([a-z0-9+#-]+)/i.exec(code.className || "");
      const lang = langMatch ? langMatch[1].toLowerCase() : null;
      try {
        if (lang && window.hljs.getLanguage(lang)) {
          window.hljs.highlightElement(code);
        } else if (!lang && code.textContent && code.textContent.trim()) {
          const result = window.hljs.highlightAuto(code.textContent);
          code.innerHTML = result.value;
          code.classList.add("hljs");
        }
      } catch (e) {
        console.warn("hljs highlight failed:", e);
      }
    }
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "code-copy-btn";
    btn.setAttribute("aria-label", "Copy code");
    btn.title = "Copy code";
    btn.innerHTML = `
      <svg class="code-copy-icon-idle" viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
        <path d="M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z" fill="currentColor"/>
      </svg>
      <svg class="code-copy-icon-ok" viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
        <path d="M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z" fill="currentColor"/>
      </svg>`;
    btn.addEventListener("click", async (ev) => {
      ev.stopPropagation();
      const text = code ? code.textContent || "" : pre.textContent || "";
      let ok = true;
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(text);
        } else {
          const ta = document.createElement("textarea");
          ta.value = text;
          ta.setAttribute("readonly", "");
          ta.style.position = "absolute";
          ta.style.left = "-9999px";
          document.body.appendChild(ta);
          ta.select();
          ok = document.execCommand("copy");
          document.body.removeChild(ta);
        }
      } catch (e) {
        console.warn("code copy failed", e);
        ok = false;
      }
      btn.classList.toggle("code-copy-btn--ok", ok);
      btn.setAttribute("aria-label", ok ? "Copied" : "Copy failed");
      btn.title = ok ? "Copied" : "Copy failed";
      if (btn._copyFlashTimer) clearTimeout(btn._copyFlashTimer);
      btn._copyFlashTimer = setTimeout(() => {
        btn.classList.remove("code-copy-btn--ok");
        btn.setAttribute("aria-label", "Copy code");
        btn.title = "Copy code";
        btn._copyFlashTimer = null;
      }, 1400);
    });
    pre.appendChild(btn);
  }
}

function applyMarkdown(bubbleEl, text) {
  // Cache the raw markdown source on the bubble so the A9 copy
  // button always has the latest text after a streaming
  // re-render that wiped innerHTML. Stored on the element
  // itself (not a child) so the cache survives the reset.
  bubbleEl._rawText = text;
  bubbleEl.innerHTML = renderMarkdown(text);
  decorateSafeLinks(bubbleEl);
  decorateCodeBlocks(bubbleEl);
  renderMath(bubbleEl);
  // `innerHTML = ...` above wiped every child including the
  // per-bubble replay / copy / edit / regenerate buttons.
  // Re-attach the ones that were already mounted (the
  // `_xxxBtn` references survive because they live on the
  // element itself, not a child).
  if (bubbleEl._replayBtn || bubbleEl.classList.contains("chat-message--markdown")) {
    ensureReplayButton(bubbleEl);
    refreshReplayButtonVisibility();
  }
  if (bubbleEl._copyBtn && bubbleEl.classList.contains("chat-assistant")) {
    ensureCopyButton(bubbleEl, "assistant");
  }
  if (bubbleEl._editBtn && bubbleEl.classList.contains("chat-user")) {
    ensureEditPencil(bubbleEl, "user");
  }
  if (bubbleEl._regenBtn) {
    ensureRegenerateButton(bubbleEl);
  }
  if (bubbleEl._forkBtn && bubbleEl.classList.contains("chat-assistant")) {
    ensureForkButton(bubbleEl);
  }
  // The tools footer holds every tool entry as a child. Re-mount
  // it once (the footer itself tracks its own list of entries).
  // We re-mount unconditionally: the `innerHTML = ...` above just
  // disconnected the footer from the DOM (its `isConnected` is
  // now `false`), so the previous `isConnected` guard dropped it
  // forever and the user saw the prose with no footer at all.
  if (bubbleEl._toolsFooterEl) {
    const replayBtn = bubbleEl._replayBtn;
    if (replayBtn) {
      bubbleEl.insertBefore(bubbleEl._toolsFooterEl, replayBtn);
    } else {
      bubbleEl.appendChild(bubbleEl._toolsFooterEl);
    }
  }
  if (bubbleEl._weatherCards && bubbleEl._weatherCards.length > 0) {
    const replayBtn = bubbleEl._replayBtn;
    for (const card of bubbleEl._weatherCards) {
      bubbleEl.insertBefore(card, replayBtn);
    }
  }
  // Pending approval cards are direct children of the bubble too —
  // and a `requestAnimationFrame` render scheduled by the LAST
  // content delta can fire AFTER `appendApprovalCard` created the
  // card (the tool_call / tool_result frames are processed before
  // the pending frame runs). Without this re-mount the card was
  // destroyed by the `innerHTML` reset above and the user had no
  // way to authorize until a full page reload (renderHistory has
  // no rAF race and re-created the card).
  if (bubbleEl._approvalCards && bubbleEl._approvalCards.length > 0) {
    const replayBtn = bubbleEl._replayBtn;
    for (const card of bubbleEl._approvalCards) {
      bubbleEl.insertBefore(card, replayBtn);
    }
  }
  // Same for the "Préparation de la réponse…" placeholder: while
  // `--tool-pending` hides the prose, the placeholder is the only
  // visible indicator — re-mount it so a mid-pending content tick
  // does not leave the bubble looking frozen.
  if (
    bubbleEl.classList.contains("chat-message--tool-pending")
    && bubbleEl._toolLoadingEl
  ) {
    bubbleEl.appendChild(bubbleEl._toolLoadingEl);
  }
  // The reasoning `<details>` pill is wiped by the `innerHTML` reset
  // above too. Re-mount it in its original slot (above the markdown
  // body) so the collapsed "Reasoning" pill survives content ticks —
  // during a tool run it is the only visible trace of the thinking.
  // `chat-message--markdown` is a class on the bubble itself, not on
  // a child, so `querySelector` would never match it; anchor on
  // `firstChild` to keep the pill at the very top of the bubble.
  if (bubbleEl._reasoningEl) {
    bubbleEl.insertBefore(bubbleEl._reasoningEl, bubbleEl.firstChild);
  }
}

/**
 * Create (or recreate) the per-bubble replay button and attach it
 * to `bubbleEl`. Used after any operation that overwrites
 * `bubbleEl.innerHTML` (live-stream loader, applyMarkdown,
 * finalSource write) so the button survives.
 *
 * Returns the button instance; idempotent — calling twice on the
 * same bubble returns the existing button instead of stacking
 * duplicates.
 */
function ensureReplayButton(bubbleEl) {
  let btn = bubbleEl._replayBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-replay";
  btn.setAttribute("aria-label", "Replay this message aloud");
  btn.title = "Replay this message aloud";
  // Both SVGs are baked in so CSS can swap which one is
  // visible via the `--playing` class — a JS-driven path
  // swap would race with the cached-rebuild pattern.
  btn.hidden = false;
  btn.innerHTML = `
    <svg class="chat-message-replay-icon-idle" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77 0-4.28-2.99-7.86-7-8.77z" fill="currentColor"/>
    </svg>
    <svg class="chat-message-replay-icon-playing" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", () => replayMessage(bubbleEl, btn));
  bubbleEl.appendChild(btn);
  bubbleEl._replayBtn = btn;
  return btn;
}

/**
 * A9: per-bubble copy button. Mirrors `ensureReplayButton`'s
 * cached-rebuild pattern — every `applyMarkdown` rewrites
 * `bubbleEl.innerHTML`, so the button is re-attached on demand
 * from the cached `bubbleEl._copyBtn` reference. The click
 * handler writes the bubble's `_rawText` (or plain textContent
 * for non-markdown bubbles) to the clipboard via the async
 * `navigator.clipboard.writeText` API; a transient failure
 * surfaces a console warning rather than throwing into the
 * UI event loop.
 */
function ensureCopyButton(bubbleEl, role) {
  let btn = bubbleEl._copyBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-copy";
  const isAssistant = role === "assistant";
  btn.setAttribute(
    "aria-label",
    isAssistant ? "Copy as Markdown" : "Copy message text"
  );
  btn.title = isAssistant ? "Copy as Markdown" : "Copy message text";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    copyBubbleToClipboard(bubbleEl, isAssistant);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._copyBtn = btn;
  return btn;
}

async function copyBubbleToClipboard(bubbleEl, asMarkdown) {
  // Prefer the cached raw text (set by `appendBubble` and
  // updated on every `applyMarkdown` call) over textContent so
  // a streaming re-render that wiped innerHTML does not lose
  // the original markdown source.
  const raw = (bubbleEl._rawText ?? "").toString();
  const payload = asMarkdown
    ? raw
    : (raw || (bubbleEl.textContent || ""));
  if (!payload) return;
  let ok = true;
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(payload);
    } else {
      // Non-secure-context fallback (the clipboard API is
      // unavailable on http:// non-localhost).
      const ta = document.createElement("textarea");
      ta.value = payload;
      ta.setAttribute("readonly", "");
      ta.style.position = "absolute";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      ta.select();
      ok = document.execCommand("copy");
      document.body.removeChild(ta);
    }
  } catch (e) {
    console.warn("chat.js: clipboard write failed", e);
    ok = false;
  }
  flashCopyFeedback(bubbleEl, ok);
}

function flashCopyFeedback(bubbleEl, ok) {
  const btn = bubbleEl._copyBtn;
  if (!btn) return;
  if (btn._copyFlashTimer) {
    clearTimeout(btn._copyFlashTimer);
  }
  // Path swap carries the icon shape, the modifier class
  // carries the colour — split so a future visual tweak
  // only touches CSS.
  const checkPath = "M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z";
  const crossPath = "M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z";
  const origPath = "M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z";
  const path = btn.querySelector("svg path");
  if (path) path.setAttribute("d", ok ? checkPath : crossPath);
  btn.classList.add(ok
    ? "chat-message-copy--flash-ok"
    : "chat-message-copy--flash-fail");
  btn.setAttribute("aria-label", ok ? "Copied" : "Copy failed");
  btn.setAttribute("title", ok ? "Copied" : "Copy failed");
  btn._copyFlashTimer = setTimeout(() => {
    if (path) path.setAttribute("d", origPath);
    btn.classList.remove(
      "chat-message-copy--flash-ok",
      "chat-message-copy--flash-fail",
    );
    const isAssistant = bubbleEl.classList.contains("chat-assistant");
    btn.setAttribute(
      "aria-label",
      isAssistant ? "Copy as Markdown" : "Copy message text",
    );
    btn.setAttribute(
      "title",
      isAssistant ? "Copy as Markdown" : "Copy message text",
    );
    btn._copyFlashTimer = null;
  }, 1400);
}

/**
 * A3: edit pencil on user bubbles. Click swaps the bubble's
 * textContent for a `<textarea>` + Save / Cancel buttons, then
 * PATCHes the server with the optimistic-concurrency `version`
 * and truncates every later message so the next LLM turn sees a
 * clean state. The pencil rides the same cached-rebuild pattern
 * as `ensureReplayButton` so it survives every `applyMarkdown`.
 */
function ensureEditPencil(bubbleEl, role) {
  if (role !== "user") return null;
  let btn = bubbleEl._editBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-edit-pencil";
  btn.setAttribute("aria-label", "Edit this message");
  btn.title = "Edit this message";
  // Material edit / pencil silhouette. Inline SVG (not the
  // earlier ✎ Unicode glyph) so the visual weight matches
  // the replay / copy / regenerate icons in the same row.
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25zM20.71 7.04c.39-.39.39-1.02 0-1.41l-2.34-2.34a.9959.9959 0 0 0-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    startEditUserBubble(bubbleEl, btn);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._editBtn = btn;
  return btn;
}

/**
 * A3: regenerate button on the LAST assistant bubble. The
 * visibility is a two-tier gate (CSS for streaming, JS for the
 * widget-only case) — same as `ensureReplayButton` and the
 * A9 copy button. The click handler POSTs to
 * `/v1/chat/session/:sid/regenerate` (the server drops the last
 * assistant row), then re-streams the reply through the
 * existing `streamReply` path.
 */
function ensureRegenerateButton(bubbleEl) {
  let btn = bubbleEl._regenBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-regenerate";
  btn.setAttribute("aria-label", "Regenerate the last reply");
  btn.title = "Regenerate the last reply";
  // Circular-arrow SVG (not the earlier ↻ Unicode glyph) so
  // the visual weight matches the replay / copy / edit
  // icons in the same row.
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
      <path d="M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z" fill="currentColor"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    regenerateLastAssistant();
  });
  bubbleEl.appendChild(btn);
  bubbleEl._regenBtn = btn;
  return btn;
}

/**
 * Walk the live `#chat-messages` and attach the regenerate
 * button to the LAST assistant bubble only. Older assistant
 * bubbles stay button-less — the plan explicitly defers
 * "regenerate any past turn" to a follow-up.
 */
function refreshRegenerateButtonVisibility() {
  const all = messagesEl.querySelectorAll(".chat-assistant");
  const last = all[all.length - 1];
  messagesEl.querySelectorAll(".chat-message-regenerate").forEach((btn) => {
    const bubble = btn.closest(".chat-assistant");
    if (bubble !== last) {
      btn.remove();
    }
  });
  if (last && !last.classList.contains("chat-message--streaming")
      && !last.classList.contains("chat-message--widget-only")) {
    ensureRegenerateButton(last);
  }
}

function ensureForkButton(bubbleEl) {
  let btn = bubbleEl._forkBtn;
  if (btn && btn.isConnected) return btn;
  btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-message-fork";
  btn.setAttribute("aria-label", "Fork the conversation from this message");
  btn.title = "Fork from here";
  btn.innerHTML = `
    <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"
         fill="none" stroke="currentColor" stroke-width="2"
         stroke-linecap="round" stroke-linejoin="round">
      <line x1="6" y1="3" x2="6" y2="15"/>
      <circle cx="18" cy="6" r="3"/>
      <circle cx="6" cy="18" r="3"/>
      <path d="M18 9a9 9 0 0 1-9 9"/>
    </svg>`;
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    forkFromBubble(bubbleEl);
  });
  bubbleEl.appendChild(btn);
  bubbleEl._forkBtn = btn;
  return btn;
}

function adoptServerSessionId(id) {
  serverSessionId = id;
  try {
    localStorage.setItem(SERVER_SESSION_STORAGE_KEY, id);
  } catch (_e) {}
}

async function forkFromBubble(bubbleEl) {
  const sid = activeSessionId();
  const messageId = bubbleEl.dataset.messageId;
  const history = loadHistory(sid);
  // `computeForkPrefix` copies up to and including the fork-point
  // bubble, extending through the following `tool` entries when the
  // bubble is an assistant turn with `tool_calls` — cutting there
  // would leave an unanswered `tool_calls[]` on the wire and strict
  // upstreams (Mistral 400 / code 3230) would reject the next turn.
  const prefix = computeForkPrefix(history, messageId);
  if (prefix.length === 0) return;
  const parent = loadSessions().find((s) => s.id === sid);
  const baseTitle = (parent && parent.title) || DEFAULT_TITLE;
  const session = createSessionObj(`${baseTitle} (fork)`.slice(0, TITLE_MAX));
  saveHistory(session.id, prefix);
  persistNewSession(session);
  let forkedServerId = null;
  if (chatMessagesEnabled() && messageId) {
    try {
      const serverSid = await getServerSessionId();
      const resp = await fetch(`/v1/chat/session/${serverSid}/fork`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: JSON.stringify({ up_to_message_id: messageId }),
      });
      if (resp.ok) {
        const body = await resp.json();
        if (body && typeof body.id === "string") {
          forkedServerId = body.id;
          markMigrated(session.id);
          const listResp = await fetch(`/v1/chat/session/${forkedServerId}/messages`);
          if (listResp.ok) {
            const rows = (await listResp.json()).data || [];
            if (rows.length === prefix.length) {
              for (let i = 0; i < rows.length; i += 1) {
                prefix[i].id = rows[i].id;
                prefix[i].version = rows[i].version;
              }
              saveHistory(session.id, prefix);
            }
          }
        }
      }
    } catch (e) {
      console.warn("chat.js: server fork failed, keeping local-only fork", e);
    }
  }
  if (forkedServerId) adoptServerSessionId(forkedServerId);
  switchToSession(session.id);
}

function startEditUserBubble(bubbleEl, btn) {
  if (!bubbleEl.dataset.messageId) return;
  // Hide the pencil + copy button while the form is open so a
  // second click on the pencil cannot double-insert a form.
  btn.hidden = true;
  if (bubbleEl._copyBtn) bubbleEl._copyBtn.hidden = true;
  const text = (bubbleEl._rawText != null)
    ? bubbleEl._rawText
    : (bubbleEl.textContent || "");
  // Preserve the attachment chip tray (the `<ul
  // class="chat-message-attachments">` element rendered by the
  // composer) so the edited bubble still shows the chips
  // under the textarea.
  const chips = bubbleEl.querySelector(".chat-message-attachments");
  Array.from(bubbleEl.childNodes).forEach((n) => {
    if (n !== chips && n !== btn && n !== bubbleEl._copyBtn) {
      n.remove();
    }
  });
  // Compact form: textarea on top, hint above the buttons,
  // buttons in a single row at the bottom. The earlier
  // chunky primary buttons pushed the bubble wider than the
  // message it was editing; the new pattern is closer to
  // GitHub's inline issue-edit form.
  const form = document.createElement("form");
  form.className = "chat-message-edit-form";
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.rows = Math.min(8, Math.max(1, text.split("\n").length));
  ta.setAttribute("aria-label", "Edited message");
  form.appendChild(ta);
  // Hint sits ABOVE the button row so the action cluster
  // stays visually tight (one row, no inline `·` glyphs
  // cutting the buttons in two). The hint is `aria-hidden`
  // so screen readers don't double-announce the shortcut
  // (the buttons carry the accessible name).
  const hint = document.createElement("span");
  hint.className = "chat-message-edit-form-hint";
  hint.setAttribute("aria-hidden", "true");
  hint.textContent = "Enter to save · Shift+Enter for newline · Esc to cancel";
  form.appendChild(hint);
  const actions = document.createElement("div");
  actions.className = "chat-message-edit-form-actions";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "chat-message-edit-btn";
  cancel.textContent = "Cancel";
  cancel.addEventListener("click", () => cancelEdit(bubbleEl));
  const save = document.createElement("button");
  save.type = "submit";
  save.className = "chat-message-edit-btn chat-message-edit-btn--primary";
  save.textContent = "Save & resubmit";
  // Block the no-op save (whitespace-only edit) — clearer
  // affordance than a network round-trip that silently
  // returns. `commitEdit` already trims, but a disabled
  // button is the right UX hint.
  const refreshSaveState = () => {
    save.disabled = ta.value.trim().length === 0;
  };
  save.disabled = ta.value.trim().length === 0;
  actions.appendChild(cancel);
  actions.appendChild(save);
  form.appendChild(actions);
  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    if (save.disabled) return;
    commitEdit(bubbleEl, ta.value, btn);
  });
  // Keyboard shortcuts: Enter saves, Shift+Enter inserts a
  // newline (the user expects Enter to send in any chat
  // composer — the main `#chat-input` already follows this
  // gesture). Esc cancels.
  ta.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") {
      ev.preventDefault();
      cancelEdit(bubbleEl);
      return;
    }
    if (ev.key === "Enter" && !ev.shiftKey && !ev.isComposing) {
      ev.preventDefault();
      if (!save.disabled) {
        commitEdit(bubbleEl, ta.value, btn);
      }
    }
  });
  ta.addEventListener("input", () => {
    autosizeTextarea(ta);
    refreshSaveState();
  });
  bubbleEl.insertBefore(form, chips || null);
  bubbleEl._editForm = form;
  bubbleEl._editSaveBtn = save;
  ta.focus();
  autosizeTextarea(ta);
}

function autosizeTextarea(ta) {
  ta.style.height = "auto";
  ta.style.height = `${Math.min(ta.scrollHeight, 320)}px`;
}

function cancelEdit(bubbleEl) {
  // Re-render the bubble from the persisted history record. We
  // re-fetch the latest record so the cancel path shows whatever
  // was on disk (an edit that was committed from a different tab
  // shows up here).
  const sessionId = bubbleEl.dataset.sessionId;
  const messageId = bubbleEl.dataset.messageId;
  if (!sessionId || !messageId) return;
  const h = loadHistory(sessionId);
  const rec = h.find((m) => m.id === messageId);
  if (!rec) {
    // Row gone — fall back to wiping the bubble.
    bubbleEl.remove();
    return;
  }
  // Easiest reset: re-call `appendBubble({ persist: false })` to
  // repaint the same content + restore the buttons. We replace
  // the bubble in-place to keep the user's scroll position.
  const replacement = appendBubble(rec.role, rec.content, {
    persist: false,
    markdown: false,
    sessionId,
    messageId: rec.id,
    attachments: rec.attachments || null,
  });
  if (replacement) {
    bubbleEl.replaceWith(replacement);
  }
}

async function commitEdit(bubbleEl, newText, btn) {
  const sessionId = bubbleEl.dataset.sessionId;
  const messageId = bubbleEl.dataset.messageId;
  if (!sessionId || !messageId) return;
  const trimmed = (newText || "").trim();
  if (!trimmed) return;
  // Optimistic-concurrency: read the version from the bubble
  // (set by `appendBubble` from the server response on first
  // write, or from the local history record on hydration).
  const version = parseInt(bubbleEl.dataset.version || "1", 10);
  const h = loadHistory(sessionId);
  const idx = h.findIndex((m) => m.id === messageId);
  if (idx === -1) return;
  try {
    const updated = await editMessageOnServer(
      sessionId, messageId, trimmed, version,
    );
    // Truncate the local history past the edited message so
    // the rendered DOM matches the server (the server keeps
    // the slice up to `idx + 1` as well; the next LLM turn
    // will see a clean state).
    h[idx].content = updated.content;
    h[idx].version = updated.version;
    bubbleEl.dataset.version = String(updated.version);
    bubbleEl._rawText = updated.content;
    const truncated = h.slice(0, idx + 1);
    saveHistory(sessionId, truncated);
    renderHistory(sessionId);
    enqueueTurn(() => streamReply(sessionId, trimmed));
  } catch (e) {
    if (e && e.status === 409) {
      showEditConflict(bubbleEl);
      return;
    }
    if (e && e.status === 403) {
      showEditForbidden(bubbleEl);
      return;
    }
    if (e && e.status === 404) {
      showEditMissing(bubbleEl);
      return;
    }
    console.warn("chat.js: edit message failed", e);
    showEditGenericError(bubbleEl, e?.message || String(e));
  }
}

function showEditConflict(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "This message changed on the server — reload to see the latest.",
  );
}

function showEditForbidden(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "You do not have permission to edit this message.",
  );
}

function showEditMissing(bubbleEl) {
  showEditInlineError(
    bubbleEl,
    "This message no longer exists on the server.",
  );
}

function showEditGenericError(bubbleEl, msg) {
  showEditInlineError(bubbleEl, `Edit failed: ${msg}`);
}

function showEditInlineError(bubbleEl, msg) {
  const form = bubbleEl._editForm;
  if (!form) {
    console.warn("chat.js: cannot show edit error — form is gone", msg);
    return;
  }
  let err = form.querySelector(".chat-message-edit-error");
  if (!err) {
    err = document.createElement("p");
    err.className = "chat-message-edit-error";
    form.appendChild(err);
  }
  err.textContent = msg;
}

async function regenerateLastAssistant() {
  const sid = activeSessionId();
  if (!sid) return;
  // Abort an in-flight stream so its `finally` block fires
  // BEFORE we touch the local history — the `finally` writes
  // the partial assistant turn to history and POSTs it to the
  // server, which would race with our local delete below.
  if (inflight) {
    inflight.controller.abort();
    await new Promise((r) => setTimeout(r, 0));
  }
  // Drop the last assistant from local history FIRST so the
  // user sees immediate visual feedback AND the upcoming
  // `streamReply` (which bails when the last history entry is
  // not a user turn) sees a clean tail.
  const h = loadHistory(sid);
  let removedAny = false;
  for (let i = h.length - 1; i >= 0; i--) {
    if (h[i].role === "user") {
      if (i < h.length - 1) {
        h.length = i + 1;
        removedAny = true;
      }
      break;
    }
  }
  if (removedAny) {
    saveHistory(sid, h);
    renderHistory(sid);
    refreshExportMenuVisibility();
  }
  const serverSid = await getServerSessionId();
  try {
    const resp = await fetch(`/v1/chat/session/${serverSid}/regenerate`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
    });
    if (!resp.ok && resp.status !== 204) {
      const body = await resp.text().catch(() => "");
      throw new Error(`regenerate failed: HTTP ${resp.status} ${body}`);
    }
  } catch (e) {
    // Non-fatal: the local delete above already cleared the
    // bubble, and the next streamReply will POST a fresh
    // assistant turn so the table stays consistent.
    console.warn("chat.js: regenerate HTTP failed; local delete already applied", e);
  }
  for (let i = h.length - 1; i >= 0; i--) {
    if (h[i].role === "user") {
      const userText = h[i].content;
      enqueueTurn(() => streamReply(sid, userText));
      return;
    }
  }
}

// ---- Server-side message store helpers -----------------------------------
//
// Plan 1791464974103 §1.4: the localStorage copy of every
// session is a hydration cache, not the only source of truth.
// On the first authenticated load, every not-yet-migrated
// session is POSTed to `/v1/chat/session/:sid/messages` (one
// message at a time so a transient failure retries the tail
// only). Subsequent appends / edits go through the same route.
//
// Every helper below is a no-op when the server does not
// advertise the `chat_messages` feature (a build without the
// migration; the UI keeps using localStorage only).

function chatMessagesEnabled() {
  return Boolean(window.__nagentFeatures && window.__nagentFeatures.chat_messages);
}

async function appendMessageToServer(sessionId, msg) {
  if (!chatMessagesEnabled()) return null;
  if (!msg.content || !msg.content.trim()) return null;
  const serverSid = await getServerSessionId();
  const resp = await fetch(`/v1/chat/session/${serverSid}/messages`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...window.nagentAuth?.csrfHeaders(),
    },
    body: JSON.stringify({
      role: msg.role,
      content: msg.content,
      model: msg.model || null,
      reasoning: msg.reasoning || undefined,
    }),
  });
  if (!resp.ok) {
    throw await asHttpError(resp, "appendMessageToServer");
  }
  const body = await resp.json();
  return body.id || null;
}

async function editMessageOnServer(sessionId, messageId, content, version) {
  if (!chatMessagesEnabled()) {
    // Local-only edit (localStorage is the only source of
    // truth on builds without the table).
    return { id: messageId, content, version };
  }
  const serverSid = await getServerSessionId();
  const resp = await fetch(
    `/v1/chat/session/${serverSid}/messages/${messageId}`,
    {
      method: "PATCH",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
      body: JSON.stringify({ content, version }),
    },
  );
  if (!resp.ok) {
    throw await asHttpError(resp, "editMessageOnServer");
  }
  return await resp.json();
}

async function asHttpError(resp, ctx) {
  const body = await resp.text().catch(() => "");
  const e = new Error(`${ctx}: HTTP ${resp.status} ${body}`);
  e.status = resp.status;
  e.body = body;
  return e;
}

async function migrateSessionToServer(sessionId) {
  if (!chatMessagesEnabled()) return;
  if (isMigrated(sessionId)) return;
  const history = loadHistory(sessionId);
  if (!history.length) {
    markMigrated(sessionId);
    return;
  }
  const serverSid = await getServerSessionId();
  for (const msg of history) {
    if (!msg.role || !["user", "assistant", "system"].includes(msg.role)) {
      // Skip tool traces / malformed rows — the server
      // CHECK constraint would refuse them.
      continue;
    }
    try {
      await fetch(`/v1/chat/session/${serverSid}/messages`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...window.nagentAuth?.csrfHeaders(),
        },
        body: JSON.stringify({
          role: msg.role,
          content: msg.content || "",
          model: msg.model || null,
          reasoning: msg.reasoning || undefined,
        }),
      });
    } catch (e) {
      // Don't mark migrated on failure — the next load retries
      // the tail.
      console.warn("chat.js: migrateSessionToServer POST failed", e);
      return;
    }
  }
  markMigrated(sessionId);
}

async function migrateAllSessionsToServer() {
  if (!chatMessagesEnabled()) return;
  const sessions = loadSessions();
  for (const s of sessions) {
    if (!isMigrated(s.id)) {
      await migrateSessionToServer(s.id);
    }
  }
}

// Schedule a markdown re-render of `bubbleEl` for the next animation
// frame. If a render is already pending, the call is a no-op — the
// pending render will use the latest `accumulated` text by closure.
// This keeps the streaming path at most one render per frame even if
// tokens arrive in bursts.
function scheduleMarkdownRender(bubbleEl, getText) {
  if (bubbleEl.dataset.mdPending === "1") return;
  bubbleEl.dataset.mdPending = "1";
  requestAnimationFrame(() => {
    bubbleEl.dataset.mdPending = "0";
    applyMarkdown(bubbleEl, getText());
  });
}

const $ = (id) => document.getElementById(id);
// The chat UI lives inside `<template id="app-shell-template">`
// and only enters the DOM after `auth.js` mounts the shell
// (typically after a `/api/me` probe). A plain module-level
// `document.getElementById` returns `null` for that reason — so
// every access site that does `formEl.hidden = true` would
// crash on the pre-mount null. We solve this with a `Proxy`
// that re-queries the DOM on every property access; reads + writes
// both forward to the live element (which may still be null, in
// which case they no-op or return undefined). This keeps every
// existing call site (`formEl.addEventListener`,
// `stopBtn.hidden = false`, `inputEl.focus()`, …) unchanged.
function lazyEl(id) {
  // Pre-mount stub. Built fresh per access so the iterable
  // markers (`Symbol.iterator`, `Symbol.toPrimitive`, …) point at
  // the proxy itself, not at a shared frozen object that some
  // other pre-mount code might mutate.
  const iterator = function* () {};
  // Single canonical "pre-mount DOM stub" used as the value for
  // every property access. The same stub object backs:
  // - `messagesEl.children`            → iterable (empty)
  // - `messagesEl.querySelectorAll(…)` → iterable (empty)
  // - `messagesEl.querySelector(…)`    → itself (callers usually
  //                                     check for null; the stub
  //                                     is truthy so `if (el)`
  //                                     branches still take the
  //                                     "exists" path)
  // - `messagesEl.appendChild(…)`      → no-op (function call)
  // - `messagesEl.innerHTML = ""`      → setter no-op
  // - `messagesEl.value`               → empty string
  // - `messagesEl.focus()`             → no-op
  //
  // The get trap returns `makeStub()` for ANY property so chained
  // access (`messagesEl.children.querySelectorAll(...)`) terminates
  // in the same iterable stub — `[...stub]` and
  // `for (const x of stub)` both yield zero iterations.
  const makeStub = () => {
    const stub = function () {};
    return new Proxy(stub, {
      get(_t, prop) {
        if (prop === Symbol.iterator) return iterator;
        if (prop === "length") return 0;
        if (prop === "value"
            || prop === "innerHTML"
            || prop === "textContent"
            || prop === "outerHTML") return "";
        return makeStub();
      },
      has(_t, prop) {
        return prop === Symbol.iterator
          || prop === "length"
          || prop === "value"
          || prop === "innerHTML"
          || prop === "textContent";
      },
      set() { return true; },
      // Calling the stub as a function (`messagesEl.querySelectorAll(".x")`,
      // `messagesEl.appendChild(node)`, `messagesEl.focus()`, …) must
      // return an iterable stub, NOT `undefined`, so that the caller
      // can spread / chain without throwing. Returning the stub
      // itself makes every chain terminate in the same iterable
      // no-op. Bind to a fresh `this` so callers that read the
      // returned object's properties still see the stub markers.
      apply() { return makeStub(); },
      // `Symbol.iterator` is set via the `get` trap above; the
      // constructor trap (`construct`) is needed so `new
      // messagesEl.SomeCtor()` (rare, but a few libs do this on
      // collections) also returns an iterable stub instead of
      // throwing "is not a constructor".
      construct() { return makeStub(); },
    });
  };
  return new Proxy(
    { _id: id },
    {
      get(_t, prop) {
        if (prop === "_id") return id;
        const el = document.getElementById(id);
        if (el == null) {
          // Pre-mount access (e.g. an event fires while the chat UI
          // is still inside `<template id="app-shell-template">`).
          // Returns a safe stub so chained property reads terminate
          // without throwing; the real render runs after
          // `app-shell-mounted`. Callers that need guaranteed
          // mount-time wiring should attach their listeners inside
          // an `app-shell-mounted` handler — see
          // `wireFormOnce` / `wireLocationControlsOnce` /
          // `wireChatSidebarOnce`.
          return makeStub();
        }
        const v = el[prop];
        return typeof v === "function" ? v.bind(el) : v;
      },
      set(_t, prop, value) {
        const el = document.getElementById(id);
        if (el == null) return true;
        el[prop] = value;
        return true;
      },
      has(_t, prop) {
        const el = document.getElementById(id);
        return el != null && prop in el;
      },
    },
  );
}
const messagesEl   = lazyEl("chat-messages");
const formEl       = lazyEl("chat-form");
const inputEl      = lazyEl("chat-input");
const sendBtn      = lazyEl("chat-send");
const stopBtn      = lazyEl("chat-stop");
const clearBtn     = lazyEl("chat-clear");
const modelEl      = lazyEl("chat-model");
const modelBtnEl   = lazyEl("chat-model-btn");
const modelDropdownEl = lazyEl("chat-model-dropdown");
const modelFilterEl = lazyEl("chat-model-filter");
const modelOptionsEl = lazyEl("chat-model-options");
let _modelComboWired = false;
function modelLabelFor(fullId) {
  const opt = Array.from(modelEl.options).find((o) => o.value === fullId);
  return opt ? opt.textContent : fullId;
}
function syncModelButton() {
  if (window.__nagentModelCombo) {
    window.__nagentModelCombo.sync();
    return;
  }
  if (modelBtnEl) modelBtnEl.textContent = modelEl.value ? modelLabelFor(modelEl.value) : "(no models)";
}
function closeModelDropdown() {
  if (window.__nagentModelCombo) {
    window.__nagentModelCombo.close();
    return;
  }
  if (modelDropdownEl) modelDropdownEl.hidden = true;
  if (modelBtnEl) modelBtnEl.setAttribute("aria-expanded", "false");
}
function filterModelOptions() {
  const q = (modelFilterEl?.value || "").trim().toLowerCase();
  if (!modelOptionsEl) return;
  for (const item of Array.from(modelOptionsEl.querySelectorAll("li.chat-model-option"))) {
    const hay = `${item.textContent} ${item.dataset.provider || ""} ${item.dataset.providerLabel || ""}`.toLowerCase();
    item.hidden = q !== "" && !hay.includes(q);
  }
  for (const gh of Array.from(modelOptionsEl.querySelectorAll("li.chat-model-group"))) {
    const groupItems = Array.from(modelOptionsEl.querySelectorAll(`li.chat-model-option[data-group="${gh.dataset.group}"]`));
    gh.hidden = groupItems.every((i) => i.hidden);
  }
}
function selectModel(fullId) {
  modelEl.value = fullId;
  saveSelectedModel(fullId);
  syncModelButton();
  closeModelDropdown();
  modelEl.dispatchEvent(new Event("change"));
}
function wireModelCombo() {
  if (window.__nagentModelCombo || _modelComboWired || !modelBtnEl || !modelDropdownEl) return;
  _modelComboWired = true;
  modelBtnEl.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const open = modelDropdownEl.hidden;
    modelDropdownEl.hidden = !open;
    modelBtnEl.setAttribute("aria-expanded", String(open));
    if (open && modelFilterEl) {
      modelFilterEl.value = "";
      filterModelOptions();
      modelFilterEl.focus();
    }
  });
  document.addEventListener("click", (ev) => {
    if (!modelDropdownEl.hidden && !modelDropdownEl.contains(ev.target) && ev.target !== modelBtnEl) {
      closeModelDropdown();
    }
  });
  if (modelFilterEl) modelFilterEl.addEventListener("input", filterModelOptions);
  if (modelOptionsEl) {
    modelOptionsEl.addEventListener("click", (ev) => {
      const item = ev.target?.closest?.("li.chat-model-option");
      if (item && item.dataset.fullId) selectModel(item.dataset.fullId);
    });
  }
}
// `systemEl.value` is an *extension* appended after the server's
// default system prompt (env `LLM_SYSTEM_PROMPT` / TOML
// `[llm].system_prompt`); the proxy prepends the admin's prompt as
// `messages[0]`, our value goes second so the admin's intent stays
// authoritative.
const systemEl     = lazyEl("chat-system");
const tempEl       = lazyEl("chat-temperature");
const statusEl     = lazyEl("chat-status");
const disabledNoticeEl = lazyEl("chat-disabled-notice");
const sessionsListEl = lazyEl("chat-sessions");
const agentsBannerEl = $("chat-agents-banner");
const agentsBannerNamesEl = $("chat-agents-banner-names");
// Geolocation UI handles. The initial opt-in lives in the form footer;
// the status pill in the header and the advanced-panel controls show
// up only after a position has been cached. Stored as `lazyEl` proxies
// (rather than plain `document.getElementById`) because the chat UI
// lives inside `<template id="app-shell-template">` and is only
// cloned into the DOM after `auth.js` mounts the shell — a plain
// `getElementById` at module top-level would return `null` and every
// later `el.click` / `el.hidden = …` would crash or no-op.
const locationShareBtn  = lazyEl("chat-location-share");
const locationPill      = lazyEl("chat-location-pill");
const locationPillText  = lazyEl("chat-location-pill-text");
const locationAdvBox    = lazyEl("chat-location-advanced");
const locationToggleEl  = lazyEl("chat-location-toggle");
const locationRefresh   = lazyEl("chat-location-refresh");
const locationForget    = lazyEl("chat-location-forget");
const locationStatusEl  = lazyEl("chat-location-status");

// Browser-timezone UI handles. Always visible (no permission, no
// cache); the toggle mirrors the LOCATION_ENABLED_KEY pattern so a
// fresh page reload picks up the user's choice. Same `lazyEl`
// rationale as the geolocation handles — the elements are inside the
// app-shell template and only resolve once the shell mounts.
const timezoneToggleEl  = lazyEl("chat-timezone-toggle");
const timezoneStatusEl  = lazyEl("chat-timezone-status");

// Plan 1791267136806 §7.10: Settings-tab Memory opt-in toggle + the
// metadata list rendered when memory is enabled. Both elements live
// in the Settings tab; they resolve lazily through `lazyEl` so the
// chat panel can boot without the Settings tab mounted yet.
const memoryToggleEl = lazyEl("chat-memory-toggle");
const memoryListEl   = lazyEl("chat-memory-list");

// The active session id is read at every operation rather than
// cached, so a same-tab mutation (delete, new chat, switch from the
// sidebar) immediately takes effect without bookkeeping. `loadSessions`
// is the source of truth — if the cached `currentSessionId` is no
// longer valid, we fall back to the most-recently-updated session or
// create a fresh one. This keeps the invariant "there is always
// exactly one active session" without any explicit init step.
let currentSessionId = "";

// Idempotency guard for the `<select id="chat-model">` change
// listener. `loadModels()` runs more than once across the page
// lifetime (boot, visibility refresh, retry after a transient
// error), so the listener attachment must happen exactly once.
let _modelChangeWired = false;
let modelsLoaded = false;
function activeSessionId() {
  const sessions = loadSessions();
  if (sessions.some((s) => s.id === currentSessionId)) return currentSessionId;
  // Fallback: most-recent first, else create. `sortedSessions` is
  // safe on an empty array.
  const sorted = sortedSessions(sessions);
  const fallback = sorted[0] || null;
  if (fallback) {
    currentSessionId = fallback.id;
    setActiveId(currentSessionId);
    return currentSessionId;
  }
  const fresh = createSessionObj();
  persistNewSession(fresh);
  currentSessionId = fresh.id;
  setActiveId(currentSessionId);
  renderSessionList();
  return currentSessionId;
}

// One stream at a time. If a new turn arrives while a reply is
// streaming, the reply continues to completion and the new turn runs
// immediately after (no abort — the user can keep recording without
// cutting the current reply short). `inflight.sessionId` records which
// session the request belongs to so an abort persisted via the
// `finally` block writes its "(stopped)" / partial marker into the
// right place even after the user switched sessions.
let inflight = null; // { controller, assistantEl, model, sessionId }

// Serialize user turns so a reply never overlaps another reply. The
// queue also guards against cross-session bleed: when a session is
// switched, `resetTurnQueue()` reassigns the head promise so anything
// queued for the previous session is dropped before it can run.
let turnQueue = Promise.resolve();
function enqueueTurn(fn) {
  turnQueue = turnQueue.then(fn, fn);
  return turnQueue;
}
function resetTurnQueue() {
  // Replace the chain with a fresh resolved promise. Handlers already
  // attached to the old chain still resolve (each `then` is its own
  // microtask), but anything queued *after* this point lands on the
  // new chain and runs against the now-active session.
  turnQueue = Promise.resolve();
}

// ---- Status pill -----------------------------------------------------------
//
// Two sources feed the pill: the chat streaming layer (high priority)
// and `AudioCapture` (low priority). The streaming state carries both
// a text and a class so we can distinguish "model is loading" (spinner)
// from "tokens are streaming in" (spinner) and from idle / error.
//
// While a reply is in flight we also hold the audio watchdog open —
// the user is silent (waiting for Ollama to finish a cold start or
// stream tokens), and the inactivity watchdog would otherwise close
// the audio session mid-response.

let lastAudioStatus = { text: "idle", cls: "idle" };
let lastStreamState = null; // null when no reply in flight, else { text, cls }
function renderStatus() {
  const { text, cls } = lastStreamState ?? lastAudioStatus;
  statusEl.textContent = text;
  statusEl.className = "status " + cls;
}
function setAudioStatus(text, cls) {
  lastAudioStatus = { text, cls };
  renderStatus();
}
function setStreamState(state) {
  lastStreamState = state;
  renderStatus();
}

function setStreamingUi(streaming) {
  if (streaming) {
    sendBtn.hidden = true;
    stopBtn.hidden = false;
    inputEl.disabled = true;
  } else {
    sendBtn.hidden = false;
    stopBtn.hidden = true;
    inputEl.disabled = false;
    inputEl.focus();
  }
  // Mirror the streaming state to any module that owns
  // per-turn composer widgets. The composer attachment module
  // (`composer-attachments.js`) greys the paperclip + tray
  // while a turn is in flight so the user can't `×` a chip
  // mid-stream and re-add it during the same turn.
  window.dispatchEvent(new CustomEvent("chat-stream-state", {
    detail: { streaming: streaming === true },
  }));
}

// ---- History ---------------------------------------------------------------
//
// Per-session message lists live under `nagent.chat.session.<id>`.
// `loadHistory` / `saveHistory` take a session id explicitly so the
// caller can never accidentally read from or write to the wrong
// session — every persist path passes `currentSessionId` (or
// `inflight.sessionId`, in the abort/finally branch) and never reads
// `currentSessionId` lazily. The list shape is unchanged from the
// previous single-history layout (`{ role, content, ts, model }`), so
// a render after a reload reproduces the same view as before.

function renderHistory(sessionId) {
  // Preserve the inline voice-graph element (Discussion-mode voice
  // oscilloscope, see docs/ui_features.md §4.10) across the wipe
  // below. The element lives as a direct child of `#chat-messages`,
  // so `messagesEl.innerHTML = ""` would otherwise orphan it and
  // silently dangle the `AudioCapture`'s `graphEl` reference — the
  // recording UI would never appear and any later `_setGraphVisible`
  // toggle would hit a detached element. Save the reference, wipe,
  // re-append after the rehydrated bubbles are in place.
  const inlineVoiceGraph = messagesEl.querySelector(".voice-graph--inline");
  messagesEl.innerHTML = "";
  let history = loadHistory(sessionId);
  // Plan 1791464974103 §2: legacy history records (created before the
  // server-mirror landed) have no `id` / `version`. Mint an id on
  // every record so edit / regenerate / copy buttons have a stable
  // key, and persist back so the next render is a no-op.
  let mintedAny = false;
  history = history.map((m) => {
    if (m.id) return m;
    mintedAny = true;
    return {
      ...m,
      id: (typeof crypto !== "undefined" && crypto.randomUUID)
        ? crypto.randomUUID()
        : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`,
      version: m.version ?? 1,
    };
  });
  if (mintedAny) saveHistory(sessionId, history);
  // Track the assistant bubble the *current* tool-bubble cluster
  // should hang off. When the history contains the pattern
  // `assistant(tool_calls) → tool → … → assistant(final)`, the
  // tool bubbles belong under the *first* assistant so the second
  // assistant renders after them (matching the live-streaming
  // layout). We anchor with `toolAnchorEl`, which only advances on
  // a non-tool_call-bearing assistant.
  let lastUserOrFinalAssistantEl = null;
  let toolAnchorEl = null;
  for (const msg of history) {
    if (msg.role === "tool") {
      // Render each tool entry under the current tool anchor so
      // reloads reproduce the same DOM as the live stream.
      if (toolAnchorEl) {
        const id = msg.tool_call_id || "";
        const name = msg.name || "tool";
        const existing = id
          ? messagesEl.querySelector(
              `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"], ` +
              `details.chat-message__tool-usage[data-tool-id="${CSS.escape(id)}"]`,
            )
          : null;
        if (!existing) {
          appendToolBubble(
            null,
            { id, name, args: null, index: 0 },
            toolAnchorEl,
          );
        }
        const summary = msg.summary
          || (msg.content ? truncateSummary(msg.content) : "");
        resolveToolBubble(null, {
          id,
          name,
          ok: !msg.needs_approval,
          summary,
          content: msg.content,
          needs_approval: msg.needs_approval === true,
          prompt: msg.prompt || null,
        });
      }
      continue;
    }
    if (msg.role === "assistant") {
      const hasToolCalls = Array.isArray(msg.tool_calls) && msg.tool_calls.length > 0;
      const bubble = appendBubble("assistant", msg.content || "", {
        persist: false,
        model: msg.model,
        markdown: true,
        sessionId,
        messageId: msg.id,
        version: msg.version,
        reasoning: msg.reasoning || null,
      });
      if (hasToolCalls) {
        // Anchor subsequent tool bubbles under this assistant; do
        // NOT update `lastUserOrFinalAssistantEl` so any later
        // non-tool user/system message still anchors correctly.
        toolAnchorEl = bubble;
        for (const tc of msg.tool_calls) {
          const args = (() => {
            try { return JSON.parse(tc.function?.arguments || "{}"); }
            catch (_e) { return {}; }
          })();
          appendToolBubble(
            null,
            {
              id: tc.id,
              name: tc.function?.name || "tool",
              args,
              index: 0,
            },
            bubble,
          );
        }
        // The assistant may also have rendered text alongside the
        // tool calls (the LLM often says "Let me check…"). Keep
        // the bubble as the anchor.
      } else {
        // Final reply (no tool_calls): a new anchor.
        lastUserOrFinalAssistantEl = bubble;
        toolAnchorEl = bubble;
      }
      continue;
    }
    // user / system
    const bubble = appendBubble(msg.role, msg.content || "", {
      persist: false,
      model: msg.model,
      markdown: false,
      sessionId,
      messageId: msg.id,
      version: msg.version,
      // `attachments` is a per-user-bubble array carrying the
      // `{id, name, mime, size_bytes}` summary that
      // `submitUserTurn` persisted on the originating turn.
      // The composer module's `renderChips` is what actually
      // re-renders the chip row inside the bubble — historical
      // chips are display-only (no remove button).
      attachments: msg.attachments || null,
      linkPreview: msg.linkPreview || null,
    });
    lastUserOrFinalAssistantEl = bubble;
    toolAnchorEl = null;
    continue;
  }
  // Historical assistant bubbles: collapse the inlined tools footer
  // by default so the rehydrated view matches the "retracted after
  // the reply settles" rule. Live streams collapse the same footer
  // in `streamReply`'s `finally` block.
  for (const bubble of messagesEl.querySelectorAll(".chat-assistant")) {
    const footer = bubble.querySelector(".chat-message__tools-summary");
    if (footer) footer.open = false;
  }
  // Plan 1791834996882: if the most recent history row is a
  // tool entry with `needs_approval: true`, the round was paused
  // mid-flow — a refresh left the user staring at an unresolved
  // card. Re-apply the paused state on the latest user bubble
  // so the input stays disabled until the user clicks a decision
  // button. The matching approval card was already re-rendered
  // above (see `resolveToolBubble`).
  rehydratePausedState(history);
  // Re-append the inline voice-graph at the very end so it stays
  // the last child of `#chat-messages` per §4.10 ("appended to
  // `#chat-messages`"). The wipe above removed it; the AudioCapture
  // still holds a JS reference to the element so the canvas and
  // level bindings survive the round-trip — only the DOM placement
  // needs restoring.
  if (inlineVoiceGraph) {
    messagesEl.appendChild(inlineVoiceGraph);
  }
  messagesEl.scrollTop = messagesEl.scrollHeight;
  // A3: the regenerate button is a last-bubble-only affordance
  // (older assistant bubbles stay button-less). Re-evaluate
  // after every render so a session switch / refresh sticks
  // the button to the right bubble.
  refreshRegenerateButtonVisibility();
  // A1: re-evaluate the export menu after every render — a
  // session switch (active session has no messages) re-locks
  // the menu.
  refreshExportMenuVisibility();
}

let denyPopoverSeq = 0;

function sanitizeDenyReason(text) {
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

function closeDenyReasonPopover() {
  document
    .querySelectorAll(".chat-approval-card__deny-popover")
    .forEach((el) => {
      if (typeof el._cleanup === "function") el._cleanup();
      el.remove();
    });
}

function openDenyReasonPopover(anchorEl, onConfirm) {
  closeDenyReasonPopover();
  const host =
    anchorEl.closest(".chat-approval-card, .chat-approval-modal") ||
    anchorEl.parentElement;
  if (!host) return;
  const seq = (denyPopoverSeq += 1);
  const popover = document.createElement("div");
  popover.className = "chat-approval-card__deny-popover";
  const choices = ["Données sensibles", "Mauvais moment", "Demander autrement"];
  const radios = choices.map((label) => {
    const row = document.createElement("label");
    row.className = "chat-approval-card__deny-option";
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = `deny-reason-${seq}`;
    radio.value = label;
    const text = document.createElement("span");
    text.textContent = label;
    row.appendChild(radio);
    row.appendChild(text);
    popover.appendChild(row);
    return radio;
  });
  const freeText = document.createElement("input");
  freeText.type = "text";
  freeText.className = "chat-approval-card__deny-input";
  freeText.maxLength = 500;
  freeText.placeholder = "Précision facultative…";
  popover.appendChild(freeText);
  const actions = document.createElement("div");
  actions.className = "chat-approval-card__deny-actions";
  const confirmBtn = document.createElement("button");
  confirmBtn.type = "button";
  confirmBtn.className =
    "chat-approval-card__button chat-approval-card__button--deny";
  confirmBtn.textContent = "Confirmer le refus";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "chat-approval-card__button";
  cancelBtn.textContent = "Annuler";
  actions.appendChild(confirmBtn);
  actions.appendChild(cancelBtn);
  popover.appendChild(actions);
  host.appendChild(popover);
  const anchorRect = anchorEl.getBoundingClientRect();
  const hostRect = host.getBoundingClientRect();
  popover.style.left = `${Math.max(0, anchorRect.left - hostRect.left)}px`;
  popover.style.top = `${anchorRect.bottom - hostRect.top + 4}px`;
  const onKeyDown = (e) => {
    if (e.key === "Escape") closeDenyReasonPopover();
  };
  const onDocClick = (e) => {
    if (popover.contains(e.target) || anchorEl.contains(e.target)) return;
    closeDenyReasonPopover();
  };
  popover._cleanup = () => {
    document.removeEventListener("keydown", onKeyDown);
    document.removeEventListener("click", onDocClick);
  };
  setTimeout(() => {
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("click", onDocClick);
  }, 0);
  confirmBtn.addEventListener("click", () => {
    const checked = radios.find((r) => r.checked);
    const free = freeText.value.trim();
    let reason = "";
    if (checked && free) reason = `${checked.value} — ${free}`;
    else if (checked) reason = checked.value;
    else if (free) reason = free;
    closeDenyReasonPopover();
    onConfirm(reason);
  });
  cancelBtn.addEventListener("click", () => {
    closeDenyReasonPopover();
  });
  freeText.focus();
}

/**
 * Build the standalone inline approval card and append it to
 * `assistantEl` (NOT inside the per-tool `<details>` trace, so it
 * stays visible regardless of whether the user has expanded the
 * tool entry). Idempotent: re-calling with the same `toolCallId`
 * replaces the existing card.
 *
 * The three buttons route through `sendPermissionDecision`, which
 * dispatches the matching sentinel and flips the card to the
 * "decided" state via `setApprovalCardState`. The `args` payload is
 * the tool call's arguments as a JSON-serialisable object; it is
 * rendered behind a `<details>` so the default card stays compact.
 */
function appendApprovalCard(assistantEl, { toolCallId, toolName, prompt, args }) {
  if (!assistantEl) return null;
  // Replace any prior card for the same tool call (the `tool_result`
  // event can re-fire on rehydration; we don't want stacked cards).
  const existing = assistantEl.querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (existing) existing.remove();
  const card = document.createElement("div");
  card.className = "chat-approval-card";
  card.dataset.toolId = toolCallId;
  card.dataset.state = "pending";
  // The prompt payload carries a danger level; default to "low" so a
  // missing field still produces a visible (neutral) card.
  const danger = (prompt && prompt.danger) || "low";
  card.dataset.danger = danger;
  // Header line: icon + title + tool-name chip.
  const header = document.createElement("div");
  header.className = "chat-approval-card__header";
  const icon = document.createElement("span");
  icon.className = "chat-approval-card__icon";
  icon.textContent = danger === "high" ? "⛔" : (danger === "medium" ? "⚠️" : "🔐");
  const title = document.createElement("span");
  title.className = "chat-approval-card__title";
  title.textContent = (prompt && prompt.title) || "Autorisation requise";
  const toolChip = document.createElement("code");
  toolChip.className = "chat-approval-card__tool";
  toolChip.textContent = toolName;
  header.appendChild(icon);
  header.appendChild(title);
  header.appendChild(toolChip);
  card.appendChild(header);
  // Body — the human-readable explanation from the agent.
  if (prompt && prompt.body) {
    const body = document.createElement("p");
    body.className = "chat-approval-card__body";
    body.textContent = prompt.body;
    card.appendChild(body);
  }
  // Arguments (collapsed by default — the card stays compact and the
  // curious user can still inspect the call).
  if (args && Object.keys(args).length > 0) {
    const argsDetails = document.createElement("details");
    argsDetails.className = "chat-approval-card__args";
    const argsSummary = document.createElement("summary");
    argsSummary.textContent = "Arguments";
    argsDetails.appendChild(argsSummary);
    const argsPre = document.createElement("pre");
    argsPre.className = "chat-approval-card__args-pre";
    argsPre.textContent = JSON.stringify(args, null, 2);
    argsDetails.appendChild(argsPre);
    card.appendChild(argsDetails);
  }
  // Three action buttons — green / blue / red, matching the modal.
  const buttons = document.createElement("div");
  buttons.className = "chat-approval-card__buttons";
  const allow = document.createElement("button");
  allow.type = "button";
  allow.className = "chat-approval-card__button chat-approval-card__button--allow";
  allow.textContent = "✓ Autoriser";
  allow.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "allow");
  });
  const always = document.createElement("button");
  always.type = "button";
  always.className = "chat-approval-card__button chat-approval-card__button--always";
  always.textContent = "✓ Toujours pour cette session";
  always.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "always");
  });
  const deny = document.createElement("button");
  deny.type = "button";
  deny.className = "chat-approval-card__button chat-approval-card__button--deny";
  deny.textContent = "✕ Refuser";
  deny.addEventListener("click", () => {
    openDenyReasonPopover(deny, (reason) => {
      sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
    });
  });
  buttons.appendChild(allow);
  buttons.appendChild(always);
  buttons.appendChild(deny);
  card.appendChild(buttons);
  // Post-decision summary line (hidden until the card flips to
  // `[data-state="decided"]`).
  const result = document.createElement("span");
  result.className = "chat-approval-card__result";
  card.appendChild(result);
  // Track on the bubble so `applyMarkdown`'s innerHTML reset can
  // re-mount the card (same pattern as `_weatherCards`). Drop any
  // replaced card from the tracker first so it is not re-mounted.
  assistantEl._approvalCards = (assistantEl._approvalCards || []).filter(
    (c) => c !== existing && c.dataset.toolId !== toolCallId,
  );
  assistantEl._approvalCards.push(card);
  // Insert just before the replay button so the visual flow reads
  // [tool trace] → [approval card] → [weather card] → [🔊]. When the
  // assistant bubble has no replay button yet (e.g. a paused round
  // that the user is still staring at), append to the tail.
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }
  return card;
}

/**
 * Flip a previously-pending approval card to its decided state and
 * render a one-line summary of the user's choice. Called from
 * `sendPermissionDecision` after the sentinel has been dispatched, so
 * the user sees an immediate visual confirmation that the click
 * landed even before the LLM round completes.
 */
function setApprovalCardState(toolCallId, kind, toolName, reason = null) {
  closeDenyReasonPopover();
  const card = messagesEl.querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (!card) return;
  card.dataset.state = "decided";
  const result = card.querySelector(".chat-approval-card__result");
  if (!result) return;
  result.className = "chat-approval-card__result";
  if (kind === "allow") {
    result.classList.add("chat-approval-card__result--allow");
    result.textContent = "✓ Action autorisée";
  } else if (kind === "always") {
    result.classList.add("chat-approval-card__result--always");
    result.textContent = `✓ Toujours autoriser \`${toolName}\` pour cette session`;
  } else if (kind === "deny") {
    result.classList.add("chat-approval-card__result--deny");
    if (reason) {
      const short = reason.length > 80 ? `${reason.slice(0, 80)}…` : reason;
      result.textContent = `✕ Action refusée — ${short}`;
    } else {
      result.textContent = "✕ Action refusée";
    }
  }
}

function appendBubble(role, text, {
  persist = true, model = null, markdown = false, sessionId = null,
  attachments = null, messageId = null, version = null, linkPreview = null,
  reasoning = null,
} = {}) {
  // `sessionId` is required on every persist path: a missing id is a
  // programming error, and silently dropping into the active session
  // is exactly the cross-session bleed this refactor is meant to
  // prevent. Render-only callers (history hydration) pass `persist:
  // false` and don't need a sessionId.
  const sid = sessionId ?? (persist ? activeSessionId() : null);
  if (persist && !sid) {
    console.warn("appendBubble called without a sessionId; skipping persist");
    return null;
  }
  // Plan 1791464974103 §2: every bubble gets a stable per-message
  // id. The id is client-minted for the live-stream assistant
  // bubble and stamped on `dataset.messageId` so the A3
  // regenerate / copy button can find it again. The server
  // mints its own id on the append round-trip; the post-promise
  // reconciliation below updates the bubble to the canonical
  // server id when the two differ.
  const id = messageId
    || (typeof crypto !== "undefined" && crypto.randomUUID
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`);
  const div = document.createElement("div");
  const classes = [`chat-message`, `chat-${role}`];
  // The `--markdown` modifier unlocks `white-space: normal` and the
  // markdown element styling in style.css. Without it the bubble
  // would inherit `white-space: pre-wrap` and show `## Heading`
  // literally instead of as a heading.
  if (markdown) classes.push("chat-message--markdown");
  // `--has-attachments` is the marker the CSS uses to lay the
  // per-bubble chip row directly under the user text. Only
  // user bubbles get this class (assistant bubbles are not
  // attachment senders in the current design).
  if (attachments?.length) classes.push("chat-message--has-attachments");
  div.className = classes.join(" ");
  if (sid) div.dataset.sessionId = sid;
  div.dataset.messageId = id;
  if (version != null) div.dataset.version = String(version);
  if (model && role === "assistant") div.dataset.model = model;
  // Cache the raw markdown source on the bubble so the A9
  // copy-as-markdown button always has the latest text even
  // after the streaming `applyMarkdown` rewrites the rendered
  // HTML. The cache is updated on every `applyMarkdown` call
  // (see `applyMarkdown`).
  div._rawText = text;
  if (markdown) {
    // Sanitized HTML render of the assistant reply. The text source is
    // persisted (below) — only the live bubble uses innerHTML so a
    // prompt-injection reply cannot smuggle scripts into the chat UI.
    applyMarkdown(div, text);
  } else {
    // User bubbles always render as plain text — we trust user input
    // but never interpret it as markdown so the user sees exactly
    // what they typed and we never try to render a hostile prompt as
    // a link.
    div.textContent = text;
  }
  // Reasoning pill hydrated from the persisted history (reload /
  // session switch). Re-created here so the collapsible trace looks
  // identical to the live-stream one; tracked on `_reasoningEl` so
  // later `applyMarkdown` calls keep re-mounting it at the top.
  if (reasoning && role === "assistant") {
    const details = document.createElement("details");
    details.className = "chat-message__reasoning";
    const summary = document.createElement("summary");
    summary.textContent = "Reasoning";
    details.appendChild(summary);
    const pre = document.createElement("pre");
    pre.className = "chat-message__reasoning-body";
    pre.textContent = reasoning;
    details.appendChild(pre);
    div._reasoningEl = details;
    div.insertBefore(details, div.firstChild);
  }
  // Attachment chips (composer feature). Rendered AFTER the
  // text node so the text is always the bubble's first
  // child — the live-stream loader and history hydration
  // re-render the bubble body but never touch the chip row.
  if (attachments?.length) {
    const tray = document.createElement("ul");
    tray.className = "chat-message-attachments";
    div.appendChild(tray);
    window.__nagentAttachments?.renderChips(tray, attachments);
  }
  if (linkPreview && role === "user") {
    renderLinkPreviewCard(div, linkPreview);
  }
  // Replay button: appended AFTER the markdown render so it sits
  // outside the sanitized HTML and can't be stripped by DOMPurify.
  // Only on assistant messages (user / error bubbles don't speak).
  // Always visible -- the click handler in `replayMessage`
  // implicitly enables the master `#chat-tts-check` if it's off,
  // and `probeTtsVoices` already filtered out bubbles on servers
  // without TTS support (no `GET /v1/audio/voices` response). We
  // use `ensureReplayButton` (rather than building the button
  // inline) so the same helper can re-attach the button after
  // every subsequent `innerHTML =` call on this bubble (live-
  // stream loader, applyMarkdown, finalSource write). Those calls
  // would otherwise destroy the button.
  if (role === "assistant") {
    ensureReplayButton(div);
    ensureForkButton(div);
  }
  // A9: per-bubble copy-as-markdown button. Assistant only —
  // the user already knows what they typed, so a copy
  // affordance on their own messages would be noise. The
  // per-session Export menu (§4.12) covers the round-trip
  // case without per-bubble redundancy.
  if (role === "assistant") {
    ensureCopyButton(div, role);
  }
  // A3: edit pencil on user bubbles. The pencil rides the same
  // cached-rebuild pattern as `ensureReplayButton` so it
  // survives every `applyMarkdown`. `ensureEditPencil` is a no-op
  // on roles that don't carry the affordance.
  ensureEditPencil(div, role);
  messagesEl.appendChild(div);
  // Re-pin the inline voice-graph to the end so the
  // `position: sticky; bottom: 0` CSS keeps it at the bottom of the
  // chat-messages scroll container (see
  // docs/ui_features.md §4.10). Without this the new bubble would
  // push the voice-graph above the visible bottom edge.
  ensureInlineVoiceGraphAtEnd();
  messagesEl.scrollTop = messagesEl.scrollHeight;
  // Refresh replay-button visibility AFTER the bubble is in the DOM
  // tree. `document.querySelectorAll(".chat-message-replay")` skips
  // elements in detached sub-trees, so calling this before
  // `messagesEl.appendChild(div)` would leave the new button at its
  // initial `hidden = true` state until the next master-toggle event.
  if (role === "assistant") {
    refreshReplayButtonVisibility();
    refreshRegenerateButtonVisibility();
  }
  if (persist) {
    const history = loadHistory(sid);
    history.push({
      id,
      role,
      content: text,
      ts: Date.now(),
      model,
      version: version ?? 1,
      // Persist attachments so history hydration re-renders
      // the chip row on reload. Omit the key when empty to
      // keep the on-disk shape unchanged for turns without
      // attachments (older clients ignore unknown fields).
      attachments: attachments?.length ? attachments : undefined,
      linkPreview: linkPreview || undefined,
    });
    saveHistory(sid, history);
    // First user message of a session seeds its title. We only do
    // this for the very first user turn so a long-running session
    // doesn't keep rewriting its title on every subsequent message.
    if (role === "user") {
      const userCount = history.filter((m) => m.role === "user").length;
      if (userCount === 1) {
        renameSession(sid, deriveTitle(text));
      } else {
        touchSession(sid);
      }
    } else {
      touchSession(sid);
    }
    renderSessionList();
    refreshExportMenuVisibility();
    // Fire-and-forget mirror to the server (the localStorage
    // copy stays the source of truth until the round-trip
    // returns; a transient failure is retried on the next
    // page load via the migration shim).
    appendMessageToServer(sid, {
      id, role, content: text, model,
    }).then((assignedId) => {
      if (assignedId && assignedId !== id) {
        // Server minted a different id (e.g. migration
        // path upgraded the client-minted one). Update the
        // bubble + history record so the next read uses
        // the server id.
        div.dataset.messageId = assignedId;
        const h = loadHistory(sid);
        const idx = h.findIndex((m) => m.id === id);
        if (idx !== -1) {
          h[idx].id = assignedId;
          saveHistory(sid, h);
        }
      }
    }).catch((e) => {
      console.warn("chat.js: appendMessageToServer failed", e);
    });
  }
  return div;
}

function appendError(text) {
  const div = document.createElement("div");
  div.className = "chat-message chat-error";
  div.textContent = `[error] ${text}`;
  messagesEl.appendChild(div);
  // Re-pin the inline voice-graph to the end (see `appendBubble`).
  ensureInlineVoiceGraphAtEnd();
  messagesEl.scrollTop = messagesEl.scrollHeight;
}

/// Try to parse `err` as the proxy's `model_not_found` envelope and,
/// on success, render a clickable picker over `assistantEl` that
/// swaps the model and re-runs the user's last turn. Returns `true`
/// when the picker was rendered so the caller's catch block can skip
/// its plain-text fallback.
///
/// Recognised shape:
/// ```json
/// {"error":{"type":"model_not_found","message":"...","param":"<name>","available":["a","b","c"]}}
/// ```
/// `err` is whatever the catch block in `streamReply` saw — usually
/// `Error("HTTP 404: {...body...}")` produced upstream, so we have
/// to mine the JSON out of the message.
async function renderModelNotFoundIfApplicable(assistantEl, err) {
  const body = extractErrorBodyJson(err);
  if (!body) return false;
  const errorObj = body.error;
  if (!errorObj || errorObj.type !== "model_not_found") return false;
  const requested = errorObj.param || "";
  const upstreamMessage = errorObj.message || "model not found";
  const available = Array.isArray(errorObj.available) ? errorObj.available : [];
  const sessionId = assistantEl?.dataset?.sessionId || activeSessionId();

  // Wipe the loader / partial reply / replay button so the picker
  // sits on a clean bubble. The loader was the only thing in the
  // bubble when this fires (LLM returned before any token streamed),
  // so the cost is one DOM mutation.
  assistantEl.classList.remove("chat-message--streaming");
  assistantEl.innerHTML = "";

  const wrap = document.createElement("div");
  wrap.className = "chat-model-not-found";
  const heading = document.createElement("p");
  heading.className = "chat-model-not-found-heading";
  heading.textContent = requested
    ? `Model “${requested}” is not available on the upstream.`
    : `Model not available on the upstream.`;
  wrap.appendChild(heading);
  const detail = document.createElement("p");
  detail.className = "chat-model-not-found-detail";
  detail.textContent = upstreamMessage;
  wrap.appendChild(detail);

  if (available.length > 0) {
    const list = document.createElement("div");
    list.className = "chat-model-not-found-list";
    list.setAttribute("role", "group");
    list.setAttribute("aria-label", "Available models");
    for (const id of available) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "chat-model-not-found-pick";
      btn.textContent = id;
      btn.dataset.modelId = id;
      btn.addEventListener("click", () =>
        pickModelAndRetry(btn, sessionId, requested),
      );
      list.appendChild(btn);
    }
    wrap.appendChild(list);
    const hint = document.createElement("p");
    hint.className = "chat-model-not-found-hint";
    hint.textContent =
      "Pick a model to swap the dropdown and re-send the last turn.";
    wrap.appendChild(hint);
  } else {
    // The follow-up upstream `/v1/models` query (issued by the LLM
    // proxy itself on a `model_not_found` upstream response) also
    // failed — point the user at the operator docs so they can fix
    // the upstream or set `[llm].default_model` to something the
    // backend serves.
    const hint = document.createElement("p");
    hint.className = "chat-model-not-found-hint";
    if (nagentFeatures.llm_provider && nagentFeatures.llm_provider !== "ollama") {
      // Hosted / non-Ollama upstream: there is nothing to `pull` —
      // the model either does not exist in the provider's catalog or
      // the key lacks access to it. Point at the dropdown instead.
      hint.textContent =
        "Pick another model in the dropdown, then re-send the last turn. " +
        "Or set `LLM_MODEL` / `[llm].default_model` on this server.";
    } else {
      hint.textContent =
        "Run `ollama pull <name>` on the upstream, then re-send. " +
        "Or set `OLLAMA_MODEL` / `[llm].default_model` on this server.";
    }
    wrap.appendChild(hint);
  }

  assistantEl.appendChild(wrap);
  // `finalSource` is read by the `streamReply` caller (and by the
  // replay button) to decide what to persist into history. The
  // picker is transient UI, not part of the conversation, so we
  // blank it out — the user's last turn is preserved as the most
  // recent entry and a fresh assistant bubble will replace this
  // one when they pick a model.
  return true;
}

/// Walk the `Error.message` we built upstream
/// (``HTTP 404: {"error":...}``) and pull out the JSON object. Some
/// upstream bodies are plain text (e.g. ``llm disabled``); those
/// return `null`.
function extractErrorBodyJson(err) {
  const msg = err && err.message ? String(err.message) : String(err || "");
  const idx = msg.indexOf("{");
  if (idx < 0) return null;
  // Try to parse from the first `{` to the matching `}`. We can't
  // do real bracket matching in linear time without a stack, so
  // attempt progressively-longer tails until one parses.
  for (let end = msg.length; end > idx; end--) {
    if (msg[end - 1] !== "}") continue;
    try {
      const v = JSON.parse(msg.slice(idx, end));
      if (v && typeof v === "object") return v;
    } catch (_e) {
      // keep trying
    }
  }
  return null;
}

/// Apply a model pick from the picker: update the dropdown, persist
/// the choice, and re-run the user's last user turn against the new
/// model. The previous assistant bubble (the picker) is removed
/// because it has no conversation value.
async function pickModelAndRetry(buttonEl, sessionId, requestedModelId) {
  const newId = buttonEl.dataset.modelId;
  if (!newId) return;
  // Reflect the choice in the dropdown + persisted prefs before
  // re-sending so the next reload lands on the same model.
  if (Array.from(modelEl.options).some((o) => o.value === newId)) {
    modelEl.value = newId;
  } else {
    // Upstream model list might have grown between the failed
    // request and the click; inject the option so the dropdown
    // stays in sync.
    const opt = document.createElement("option");
    opt.value = newId;
    opt.textContent = newId;
    modelEl.appendChild(opt);
    modelEl.value = newId;
  }
  saveSelectedModel(modelEl.value);
  syncModelButton();
  // Disable the picker while the retry runs so a second click does
  // not fire two parallel requests.
  const picker = buttonEl.closest(".chat-model-not-found");
  if (picker) {
    picker
      .querySelectorAll("button.chat-model-not-found-pick")
      .forEach((b) => {
        b.disabled = true;
      });
    buttonEl.classList.add("chat-model-not-found-pick--loading");
    buttonEl.textContent = `${newId}…`;
  }
  // Find the last user turn we need to re-send.
  const history = loadHistory(sessionId);
  const lastUserIdx = (() => {
    for (let i = history.length - 1; i >= 0; i--) {
      if (history[i]?.role === "user") return i;
    }
    return -1;
  })();
  if (lastUserIdx < 0) return;
  const userText = history[lastUserIdx].content || "";
  // Drop the picker bubble — its content was diagnostic only.
  const bubble = buttonEl.closest(".chat-message");
  if (bubble && bubble.parentElement === messagesEl) {
    bubble.remove();
  }
  // Re-issue the same user text against the freshly-picked model.
  await streamReply(sessionId, userText);
}

// The Discussion-mode voice oscilloscope (§4.10) lives as a direct
// child of `#chat-messages` and uses `position: sticky; bottom: 0` to
// stay pinned to the bottom of the conversation column. Every
// `messagesEl.appendChild` above pushes the bubble to the end and
// therefore pushes the voice-graph above it; without re-appending the
// graph, sticky bottom-of-the-DOM no longer matches sticky
// bottom-of-the-viewport and the widget can scroll out of view. This
// helper moves the inline voice-graph back to the last-child position
// in O(N) over `#chat-messages`'s direct children (typically < 50
// bubbles in a normal session). Safe to call when the graph is absent.
function ensureInlineVoiceGraphAtEnd() {
  for (const child of messagesEl.children) {
    if (child.classList?.contains("voice-graph--inline")) {
      messagesEl.appendChild(child);
      return;
    }
  }
}

// ---- Tool bubbles -------------------------------------------------------
//
// The LLM proxy emits two named SSE events mid-stream whenever an
// agent runs:
//
//   event: tool_call    { id, name, args, ... }
//   event: tool_result  { id, name, ok, summary, content }
//
// Each `tool_call` is rendered as a live bubble below the in-flight
// assistant message; the corresponding `tool_result` swaps the
// spinner for a `✓ <summary>` line and (when the assistant had
// `tool_calls[]`) persists a `role: "assistant" + tool_calls` entry
// followed by a `role: "tool"` entry into the chat history so a
// reload or follow-up turn keeps the agent's result in the LLM's
// context.
//
// The DOM splits the assistant message for rendering only — the
// storage model is still OpenAI-flavoured: an assistant turn with
// `tool_calls[]`, then a `role: "tool"` turn for each result. That
// matches the wire format the LLM proxy already emits and what
// Ollama expects on the next round.

const TOOL_ICON = {
  web_fetch: "\u{1F50E}",       // 🔎
  get_weather: "\u{1F324}",      // 🌤️ — matches the card's condition icon family
};

function toolIcon(name) {
  return TOOL_ICON[name] || "\u{1F6E0}"; // 🔧 (default wrench)
}

/**
 * Render a human-readable caption for a tool call. Falls back to the
 * tool name when no per-tool formatter is registered, so adding a new
 * tool never regresses to a JSON dump. The function is pure (no DOM,
 * no globals) so unit tests can call it directly.
 *
 * Decision B from the tool-footer plan: every entry in the footer
 * carries a one-line caption instead of `JSON.stringify(args)`.
 */
function describeTool(name, args, resultSummary) {
  if (name === "get_datetime") {
    const iso = args && typeof args === "object" ? args.iso : null;
    const tz = args && typeof args === "object" ? args.timezone : null;
    if (iso) {
      return `Maintenant : ${formatLocal(iso, tz)}`;
    }
    return "Date / heure actuelle";
  }
  if (name === "caldav_list_events") {
    const start = args && typeof args === "object" ? args.start : null;
    const end = args && typeof args === "object" ? args.end : null;
    if (start && end) {
      const count = extractCountFromSummary(resultSummary);
      const n = count != null ? `${count} événement(s) ` : "événements ";
      return `${n}du ${formatDate(start)} au ${formatDate(end)}`;
    }
    return "Liste des événements CalDAV";
  }
  if (name === "caldav_get_event") {
    return "Lecture d'un événement CalDAV";
  }
  if (name === "caldav_create_event") {
    const summary = args && typeof args === "object" ? args.summary : null;
    return summary ? `Créer « ${summary} »` : "Créer un événement";
  }
  if (name === "web_fetch") {
    const url = args && typeof args === "object" ? args.url : null;
    return url ? String(url) : "Visiter une URL";
  }
  if (name === "wikipedia") {
    const query = args && typeof args === "object" ? args.query : null;
    return query ? `Recherche : « ${query} »` : "Recherche Wikipédia";
  }
  if (name === "calculate") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Calcul : ${expr}` : "Calcul";
  }
  if (name === "unit_convert") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Conversion : ${expr}` : "Conversion d'unités";
  }
  if (name === "get_weather") {
    const loc = args && typeof args === "object" ? args.location : null;
    return loc ? `Météo : ${loc}` : "Météo (carte ci-dessus)";
  }
  if (name === "shortcut_create_story") {
    const storyName = args && typeof args === "object" ? args.name : null;
    const isPreview = args && typeof args === "object" && args.preview === true;
    if (isPreview) return storyName ? `Aperçu : « ${storyName} »` : "Aperçu de story";
    return storyName ? `Créer : « ${storyName} »` : "Créer une story";
  }
  if (name === "dictionary") {
    const word = args && typeof args === "object" ? args.word : null;
    return word ? `Définition : ${word}` : "Définition";
  }
  if (name === "get_stock_quote") {
    const sym = args && typeof args === "object" ? args.symbol : null;
    return sym ? `Cours : ${sym}` : "Cours de bourse";
  }
  if (name === "x_timeline") {
    return "Timeline X (abonnements)";
  }
  if (name === "read_document") {
    return "Lecture d'un document";
  }
  if (name === "config_doc") {
    return "Catalogue de services";
  }
  return name || "Outil";
}

function extractCountFromSummary(s) {
  if (!s) return null;
  const m = String(s).match(/(\d+)\s*événement/);
  return m ? Number(m[1]) : null;
}

function formatDate(iso) {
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

function formatLocal(iso, tz) {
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

/**
 * Lazily create the per-bubble tools footer (a `<details>` that holds
 * one entry per tool call). The footer sits at the bottom of the
 * assistant bubble, above the replay button. Tracked on
 * `assistantEl._toolsFooterEl` so `applyMarkdown`'s per-tick
 * `innerHTML = ""` reset can re-insert it after every wipe.
 */
function ensureToolsFooter(assistantEl) {
  if (!assistantEl) return null;
  let footer = assistantEl._toolsFooterEl;
  if (footer && footer.isConnected) return footer;
  footer = document.createElement("details");
  footer.className = "chat-message__tools-summary";
  footer.open = true;
  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-message__tools-icon";
  icon.textContent = "\u{1F6E0}";
  const label = document.createElement("span");
  label.className = "chat-message__tools-label";
  label.textContent = "Outils utilisés";
  const status = document.createElement("span");
  status.className = "chat-message__tools-status";
  status.textContent = "…";
  summary.appendChild(icon);
  summary.appendChild(label);
  summary.appendChild(status);
  footer.appendChild(summary);
  const list = document.createElement("div");
  list.className = "chat-message__tools-list";
  footer.appendChild(list);
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(footer, replayBtn);
  } else {
    assistantEl.appendChild(footer);
  }
  assistantEl._toolsFooterEl = footer;
  footer._listEl = list;
  return footer;
}

/**
 * Rebuild the footer summary line ("N outils utilisés", or "N outils
 * · 1 en attente d'autorisation") based on the live entries.
 */
function updateToolsSummaryLabel(footer) {
  if (!footer) return;
  const list = footer._listEl;
  const entries = list ? list.querySelectorAll(".chat-message__tool-entry") : [];
  let pending = 0;
  entries.forEach((entry) => {
    if (entry.dataset.state === "needs-approval" || entry.dataset.state === "pending") {
      pending += 1;
    }
  });
  const label = footer.querySelector(".chat-message__tools-label");
  const status = footer.querySelector(".chat-message__tools-status");
  const count = entries.length;
  if (label) {
    label.textContent = count <= 1
      ? "1 outil utilisé"
      : `${count} outils utilisés`;
  }
  if (status) {
    status.textContent = pending > 0
      ? `· ${pending} en attente d'autorisation`
      : (count > 0 ? "✓" : "…");
  }
}

/**
 * Render a tool bubble under `assistantEl`. Returns the entry so the
 * matching `tool_result` event can swap its contents in place.
 *
 * The "tool bubble" is now a `<details class="chat-message__tool-entry">`
 * inside the per-bubble `<details class="chat-message__tools-summary">`
 * footer. The old per-tool `<details class="chat-message__tool-usage">`
 * wrapper class is kept as an alias on the entry so existing selectors
 * (sanity tests, weather widget lookups) keep working byte-for-byte.
 */
function appendToolBubble(
  sessionId,
  { id, name, args, index },
  assistantEl,
) {
  const footer = ensureToolsFooter(assistantEl);
  const list = footer ? footer._listEl : null;
  const entry = document.createElement("details");
  entry.className = "chat-message__tool-entry chat-message__tool-usage";
  entry.dataset.toolId = id;
  entry.dataset.toolName = name;
  entry.dataset.state = "pending";
  entry.open = false;

  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-tool-icon";
  icon.textContent = toolIcon(name);
  const nameEl = document.createElement("span");
  nameEl.className = "chat-tool-name";
  nameEl.textContent = name;
  const statusEl = document.createElement("span");
  statusEl.className = "chat-tool-status";
  statusEl.textContent = "⏳";
  const captionEl = document.createElement("span");
  captionEl.className = "chat-tool-caption";
  captionEl.textContent = describeTool(name, args);
  summary.appendChild(icon);
  summary.appendChild(nameEl);
  summary.appendChild(statusEl);
  summary.appendChild(captionEl);
  entry.appendChild(summary);

  const body = document.createElement("div");
  body.className = "chat-tool-body";
  const argsDetails = document.createElement("details");
  argsDetails.className = "chat-tool-args";
  const argsSummary = document.createElement("summary");
  argsSummary.textContent = "Arguments";
  argsDetails.appendChild(argsSummary);
  const argsPre = document.createElement("pre");
  argsPre.textContent = JSON.stringify(args ?? {}, null, 2);
  argsDetails.appendChild(argsPre);
  body.appendChild(argsDetails);
  const resultDetails = document.createElement("details");
  resultDetails.className = "chat-tool-result";
  const resultSummary = document.createElement("summary");
  resultSummary.textContent = "Résultat";
  resultDetails.appendChild(resultSummary);
  const resultPre = document.createElement("pre");
  resultPre.textContent = "…";
  resultDetails.appendChild(resultPre);
  body.appendChild(resultDetails);
  entry.appendChild(body);

  if (list) {
    list.appendChild(entry);
  } else if (assistantEl) {
    const replayBtn = assistantEl.querySelector(".chat-message-replay");
    if (replayBtn) {
      assistantEl.insertBefore(entry, replayBtn);
    } else {
      assistantEl.appendChild(entry);
    }
  } else {
    messagesEl.appendChild(entry);
  }
  entry._resultPre = resultPre;
  entry._captionEl = captionEl;
  entry._statusEl = statusEl;
  entry._argsPre = argsPre;

  // Back-compat: many older paths still look up
  // `details.chat-message__tool-usage[data-tool-id]`. The new entry
  // carries both class names (see above) so those lookups continue
  // to find the entry. The wrapper element returned today is the
  // entry itself (NOT the assistant bubble footer), matching the
  // previous contract of the function.
  if (assistantEl && !assistantEl._toolUsageEls) {
    assistantEl._toolUsageEls = [];
  }
  if (assistantEl) {
    assistantEl._toolUsageEls.push(entry);
  }
  messagesEl.scrollTop = messagesEl.scrollHeight;
  updateToolsSummaryLabel(footer);

  if (sessionId && assistantEl?.classList?.contains("chat-assistant")
      && inflight && inflight.sessionId === sessionId) {
    setAssistantToolPending(assistantEl, true);
  }

  if (sessionId && !entry.dataset.persisted) {
    entry.dataset.persisted = "1";
    const h = loadHistory(sessionId);
    const last = h[h.length - 1];
    if (last && last.role === "assistant"
        && !last.tool_calls && (last.content == null || last.content === "")) {
      last.tool_calls = [{
        id,
        type: "function",
        function: { name, arguments: JSON.stringify(args || {}) },
      }];
      h[h.length - 1] = last;
    } else {
      h.push({
        role: "assistant",
        content: "",
        tool_calls: [{
          id,
          type: "function",
          function: { name, arguments: JSON.stringify(args || {}) },
        }],
        ts: Date.now(),
      });
    }
    saveHistory(sessionId, h);
  }
  return entry;
}

/**
 * Update a tool entry in place when the server emits the matching
 * `tool_result` event. Also appends the `role: "tool"` history entry
 * so the result survives reloads and rides along in future LLM turns.
 *
 * The new layout has each tool as its own `<details class="chat-message__tool-entry">`
 * inside the per-bubble tools footer. The entry carries
 * `.chat-message__tool-usage` as a back-compat class so the
 * historical CSS selectors keep matching.
 *
 * When the server sets `needs_approval: true`, the entry grows an
 * inline approval card with three buttons (Approve /
 * Approve-always / Deny). The card's click functions route through
 * `sendPermissionDecision`, which synthesises a sentinel-prefixed
 * user message and sends it through the chat-completion endpoint —
 * the server-side parser (`llm::permission::parse_decision_prefix`)
 * recognises the prefix and drives the matching action.
 */
function resolveToolBubble(
  sessionId,
  { id, name, ok, summary, content, needs_approval, prompt },
) {
  const entry = messagesEl.querySelector(
    `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"], ` +
    `details.chat-message__tool-usage[data-tool-id="${CSS.escape(id)}"]`,
  );
  const div = entry; // back-compat alias — old code reads "div"
  if (entry) {
    const statusEl = entry._statusEl || entry.querySelector(".chat-tool-status");
    const captionEl = entry._captionEl || entry.querySelector(".chat-tool-caption");
    const resultPre = entry._resultPre || entry.querySelector(".chat-tool-result pre");
    if (resultPre) resultPre.textContent = String(content ?? "");
    if (statusEl) {
      if (needs_approval) {
        statusEl.textContent = "⚠ Autorisation requise";
      } else if (ok) {
        statusEl.textContent = `✓ ${truncateSummary(summary)}`;
      } else {
        statusEl.textContent = `⚠ ${truncateSummary(summary)}`;
      }
    }
    if (captionEl) {
      captionEl.textContent = describeTool(name, guessArgs(entry), summary);
    }
    // If the user already decided on this tool (the entry carries a
    // `data-decision` attribute stamped by `sendPermissionDecision`),
    // honour that label instead of letting the synthetic
    // `ok=false` deny result flip the entry to "errored". A denied
    // tool is a user choice, not a tool error.
    const priorDecision = entry.dataset.decision;
    if (needs_approval) {
      entry.dataset.state = "needs-approval";
    } else if (priorDecision === "deny") {
      entry.dataset.state = "denied";
    } else if (priorDecision === "always") {
      entry.dataset.state = "approved-always";
    } else {
      entry.dataset.state = ok ? "approved" : "errored";
    }

    if (needs_approval && prompt) {
      // Render the inline approval card as a direct child of the
      // assistant bubble so the user does not have to expand a
      // collapsed tool trace to see the pending decision. The
      // three buttons route through `sendPermissionDecision`,
      // which dispatches the matching sentinel and collapses
      // the card. `guessArgs` reads back the JSON arguments from
      // the parent assistant `tool_calls[]` history row so the
      // card can show what the agent is about to do.
      const assistantEl = findAssistantBubble(entry);
      if (assistantEl) {
        appendApprovalCard(assistantEl, {
          toolCallId: id,
          toolName: name,
          prompt,
          args: guessArgs(entry),
        });
      }
    } else {
      // On tool error, no prose is going to stream after the tool
      // result, so collapse the wrapper now rather than waiting for
      // stream end.
      if (!ok) {
        entry.open = false;
        const assistantEl = findAssistantBubble(entry);
        if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
          setAssistantToolPending(assistantEl, false);
        }
      }
    }
    messagesEl.scrollTop = messagesEl.scrollHeight;

    if (ok && name === "get_weather") {
      try {
        const data = parseWeatherPayload(content);
        if (data) {
          const mode = detectWeatherMode(data);
          // The widget needs a "parent" node to anchor under;
          // today that was the inner `.chat-tool-bubble` div.
          // For back-compat we pass the entry itself (the new
          // layout's analogue). `renderWeatherWidget` walks up to
          // find the assistant bubble via `.closest(".chat-assistant")`,
          // so any node inside the bubble works.
          renderWeatherWidget(div, data, mode);
          if (inflight && inflight.sessionId === sessionId) {
            inflight.weatherFinalizeEl = entry;
          } else if (entry?.parentElement) {
            const assistantEl = entry.parentElement.closest(".chat-assistant");
            if (assistantEl) finalizeAssistantForToolResult(entry, assistantEl);
          }
        }
      } catch (e) {
        console.warn("weather widget render failed:", e);
      }
    }

    if (ok && name === "shortcut_create_story") {
      try {
        const parsed = JSON.parse(content);
        if (parsed && parsed.data && parsed.data.preview === true) {
          renderStoryPreviewCard(div, parsed.data);
        }
      } catch (e) {
        console.warn("story preview render failed:", e);
      }
    }
    const footer = entry?.closest(".chat-message__tools-summary");
    updateToolsSummaryLabel(footer);
  }
  if (sessionId) {
    const h = loadHistory(sessionId);
    h.push({
      role: "tool",
      tool_call_id: id,
      name: name || "",
      content: content == null ? "" : String(content),
      summary: summary || "",
      needs_approval: needs_approval === true,
      prompt: needs_approval ? prompt || null : null,
      ts: Date.now(),
    });
    saveHistory(sessionId, h);
  }
}

// Best-effort lookup of the args object attached to a tool entry.
// Today we only persist `args` indirectly via the parent assistant
// `tool_calls[]` entry, so on rehydration we fall back to the
// assistant history row. Used by `describeTool` to recompute the
// human caption after a `tool_result` lands.
function guessArgs(entry) {
  if (!entry) return null;
  const id = entry.dataset.toolId;
  const name = entry.dataset.toolName;
  const assistantEl = entry.closest(".chat-assistant");
  const sid = assistantEl?.dataset?.sessionId;
  if (sid && id) {
    const h = loadHistory(sid);
    for (let i = h.length - 1; i >= 0; i -= 1) {
      const msg = h[i];
      if (msg && msg.role === "assistant" && Array.isArray(msg.tool_calls)) {
        const tc = msg.tool_calls.find((t) => t && t.id === id);
        if (tc && tc.function) {
          try {
            const parsed = JSON.parse(tc.function.arguments || "{}");
            return parsed;
          } catch (_e) {
            return null;
          }
        }
      }
    }
  }
  return name ? {} : null;
}

/**
 * Render the inline approval card inside a tool entry. Idempotent:
 * a re-call replaces the existing card. The card's three buttons
 * dispatch the matching decision sentinel through the chat-completion
 * endpoint; the server-side parser drives the action and the LLM
 * summarises it on the next round.
 */

/**
 * Synthesise the sentinel-prefixed user message and dispatch it
 * through the chat-send path. The server-side parser recognises the
 * prefix and drives the matching action. The entry's approval card
 * is flipped to the "pending" state via `buttons.dataset.state =
 * "pending"` (CSS mutes the buttons), and the matching `tool_result`
 * SSE event resolves the entry in the next round.
 */
function sendPermissionDecision(toolCallId, toolName, kind, reason = null) {
  let sentinel;
  if (kind === "allow") sentinel = `[APPROVE:${toolCallId}]`;
  else if (kind === "always") sentinel = `[APPROVE_ALWAYS:${toolName}]`;
  else if (kind === "deny") {
    const cleanReason = reason ? sanitizeDenyReason(reason) : "";
    sentinel = cleanReason
      ? `[DENY:${toolCallId}|${cleanReason}]`
      : `[DENY:${toolCallId}]`;
  } else return;
  // Stamp the user's decision on the tool entry so the matching
  // `tool_result` event can preserve the decision label instead of
  // flipping the entry to "errored" when the synthetic deny result
  // arrives with `ok=false`.
  const entry = messagesEl.querySelector(
    `.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"], ` +
    `.chat-message__tool-usage[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (entry) {
    entry.dataset.decision = kind === "allow" ? "allow"
      : kind === "always" ? "always" : "deny";
    entry.dataset.state = kind === "deny" ? "denied"
      : kind === "always" ? "approved-always" : "approved";
  }
  // Flip the inline approval card to its decided state so the
  // user sees an immediate visual confirmation. The card's
  // buttons are hidden by CSS once `[data-state="decided"]` is
  // set, so a double-click cannot dispatch two decisions.
  setApprovalCardState(toolCallId, kind, toolName, reason);
  // Clear the streaming UI in case the user clicked before the
  // `round_paused` SSE frame landed (or on a build where the
  // frame races the click). The loader and `--streaming` class
  // are removed here too, so a stale "..." never lingers after a
  // decision. `clearRoundPaused` is a no-op when no pause is
  // active, so calling it unconditionally is safe.
  clearRoundPaused();
  // Bypass `sendTypedMessage` / `submitUserTurn` so the sentinel
  // does NOT render a user bubble. The decision is already
  // visible on the tool entry's collapsed summary (the
  // `setApprovalCardState` flip above), so a second "✓ Action
  // autorisée" bubble would be a pure duplicate. The server
  // still receives the sentinel verbatim — `streamReply` posts
  // the raw text to `/v1/chat/completions`, and the server-side
  // parser (`llm::permission::parse_decision_prefix`) drives
  // the matching action. The LLM's follow-up reply (a one-line
  // "OK" or the tool's result) lands in a fresh assistant
  // bubble, which is the only chat-level feedback the user sees.
  const sid = activeSessionId();
  if (!sid) return;
  enqueueTurn(() => streamReply(sid, sentinel));
}

/**
 * Apply the user-facing "round paused" state when the server
 * emits a `round_paused` SSE frame (plan 1791834996882). The
 * server halted the tool loop on the first gated call and is
 * waiting for the user to decide — there will be no more frames
 * for this turn. We:
 * 1. Add `.chat-message--paused` to the most recent user
 *    bubble, plus a "⏸ Waiting for approval" pill so the user
 *    can see at a glance why the assistant stopped responding.
 * 2. Set `data-paused="true"` on the chat root so the CSS can
 *    mute the textarea + send button (no pointer events, dim
 *    colour). The streaming UI is NOT active here — we manage
 *    the disable ourselves so a subsequent user send re-enables
 *    the input naturally via the normal `setStreamingUi(false)`
 *    end-of-round path.
 */

/**
 * Open the approval modal for a gated tool call. The modal is a
 * native `<dialog>` with three buttons: "Autoriser", "Toujours pour
 * cette session" (always approve for this session), and "Refuser".
 * The entry is set to pending before dispatch so the buttons are
 * visible, and the sentinel is dispatched through `sendPermissionDecision`.
 */
function openApprovalModal(prompt, toolCallId, toolName) {
  const dialog = document.getElementById("chat-approval-modal");
  if (!dialog) return;
  // Populate the modal from the cached prompt payload.
  const titleEl = dialog.querySelector(".chat-approval-modal__title");
  const bodyEl = dialog.querySelector(".chat-approval-modal__body");
  if (titleEl) titleEl.textContent = prompt.title;
  if (bodyEl) bodyEl.textContent = prompt.body;
  // Danger level is carried in the prompt payload.
  const dangerEl = dialog.querySelector(".chat-approval-modal__danger");
  if (dangerEl) {
    dangerEl.textContent = prompt.danger;
  }
  dialog.classList.add("dialog");
  dialog.classList.add("chat-approval-modal");
  // Set the data attributes the render handlers read.
  dialog.dataset.promptTitle = prompt.title;
  dialog.dataset.promptBody = prompt.body;
  dialog.dataset.danger = prompt.danger;
  dialog.querySelector(".chat-approval-modal__tool-name").textContent =
    toolName;
  dialog.querySelector(".chat-approval-modal__button--allow").textContent =
    "✓ Autoriser";
  dialog.querySelector(".chat-approval-modal__button--always").textContent =
    "✓ Toujours pour cette session";
  dialog.querySelector(".chat-approval-modal__button--deny").textContent =
    "✕ Refuser";
  // Set the entry to pending before dispatching so the buttons are
  // visible and the modal stays open.
  const entry = document.querySelector(
    `.details.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"]`
  );
  if (entry) {
    entry.dataset.state = "pending";
    dialog.classList.add("dialog");
  }
  // Wire the three buttons to sendPermissionDecision and close on
  // ESC / backdrop click.
  const closeBtn = dialog.querySelector(".chat-approval-modal__button--deny");
  if (closeBtn) {
    closeBtn.addEventListener("click", () => {
      openDenyReasonPopover(closeBtn, (reason) => {
        dialog.dataset.state = "closed";
        dialog.classList.remove("dialog");
        sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
      });
    });
  }
  // The ESC key is handled by the browser's dialog default behavior
  // (close when the user presses Escape). We also intercept the
  // backdrop click so that the modal closes and a plain DENY
  // decision is sent (the deny button itself opens the reason
  // popover via its own listener above).
  dialog.addEventListener("click", (e) => {
    if (e.target === dialog) {
      sendPermissionDecision(toolCallId, toolName, "deny");
    }
  });
}
function applyRoundPaused(evt) {
  const root = document.getElementById("chat-root") || document.body;
  root.dataset.paused = "true";
  // The server pauses on the FIRST gated call and silently drops the
  // other tool_calls of the round (tool_loop.rs "dropped silently").
  // Those entries would stay `data-state="pending"` forever, keeping
  // a stale "N en attente d'autorisation" in the footer even after
  // the user decides — mark them cancelled and refresh the count.
  // The gated entry itself is already "needs-approval" (its
  // tool_result frame arrived just before this one) and is skipped.
  const streamingAssistant = messagesEl.querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (streamingAssistant) {
    streamingAssistant
      .querySelectorAll('.chat-message__tool-entry[data-state="pending"]')
      .forEach((entry) => {
        entry.dataset.state = "cancelled";
        const statusEl = entry._statusEl
          || entry.querySelector(".chat-tool-status");
        if (statusEl) statusEl.textContent = "⏸ interrompu (round en pause)";
      });
    updateToolsSummaryLabel(streamingAssistant._toolsFooterEl);
  }
  // The assistant bubble is mid-stream when the round halts: the
  // tool loop returned before the LLM could write a single token,
  // so the `.chat-loader` (the bouncing "…") sits inside the
  // bubble forever. The model isn't thinking — the round is
  // parked on the approval card. Strip the loader, drop the
  // `--streaming` class (so the replay / regenerate buttons
  // re-attach naturally when the next round lands), and clear
  // the streaming pill so the status row falls back to idle.
  const assistantEl = messagesEl.querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
    refreshRegenerateButtonVisibility();
  }
  setStreamState(null);
  const userBubbles = messagesEl.querySelectorAll(
    ".chat-message.chat-user:not(.chat-message--error)",
  );
  const latest = userBubbles[userBubbles.length - 1];
  if (latest) {
    latest.classList.add("chat-message--paused");
    // Drop any prior pill — only one pause per user turn.
    latest.querySelectorAll(".chat-message-paused-pill").forEach((p) => p.remove());
    const pill = document.createElement("span");
    pill.className = "chat-message-paused-pill";
    pill.textContent = "⏸ En attente d'autorisation";
    pill.title = (evt && evt.reason) || "En attente d'autorisation";
    latest.appendChild(pill);
  }
}

/**
 * Clear the paused UI state when a new user turn starts. Called
 * at the top of `streamReply` (before the streaming UI takes
 * over) so the old pill is gone the moment the user types
 * anything — a permission decision or a brand-new question.
 *
 * Also called from `sendPermissionDecision` for the race where
 * the user clicks before the `round_paused` SSE frame lands;
 * the function is idempotent so a no-op when no pause is
 * active.
 */
function clearRoundPaused() {
  const root = document.getElementById("chat-root") || document.body;
  delete root.dataset.paused;
  messagesEl.querySelectorAll(".chat-message--paused").forEach((el) => {
    el.classList.remove("chat-message--paused");
  });
  messagesEl.querySelectorAll(".chat-message-paused-pill").forEach((p) => p.remove());
  // Symmetric with `applyRoundPaused`: strip the per-bubble loader
  // and the `--streaming` class so a stale "..." never lingers
  // after the user resolves the pause (whether by clicking a
  // decision button or by typing a new question). The next round
  // either drops the bubble (if the decision denies and the LLM
  // writes a short acknowledgment) or re-enters the streaming
  // path (if the decision approves and the tool runs), and both
  // paths expect a clean bubble.
  const assistantEl = messagesEl.querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
    refreshRegenerateButtonVisibility();
  }
}

/**
 * On reload, decide whether the session is paused mid-round. The
 * round is paused iff the most recent persisted tool entry has
 * `needs_approval: true` AND no later assistant/user row exists
 * that resolves it (plan 1791834996882). The approval card is
 * already re-rendered by `resolveToolBubble` above; this helper
 * only re-applies the chat-root disabled state and the user-
 * bubble pill.
 */
function rehydratePausedState(history) {
  if (!Array.isArray(history) || history.length === 0) return;
  // Walk from the tail — the first row that is either a tool
  // with `needs_approval: true`, an assistant final-answer, or a
  // user message decides the round state. Everything before is
  // historical.
  for (let i = history.length - 1; i >= 0; i -= 1) {
    const msg = history[i];
    if (!msg) continue;
    if (msg.role === "tool" && msg.needs_approval === true) {
      applyRoundPaused({
        id: msg.tool_call_id || "",
        name: msg.name || "",
        reason: msg.content || "",
      });
      return;
    }
    if (msg.role === "user" || msg.role === "assistant") {
      // The session ended cleanly on the last assistant or user
      // turn; nothing to re-pause.
      return;
    }
  }
}

// Build the structured weather card and inject it as a sibling of
// the tool trace `<details>`, NOT as a child of it. The card is the
// visible answer for `get_weather`, so it must stay readable even
// when the user collapses the tool summary; tucking it inside the
// `<details>` made it disappear with the summary (caught in a UX
// review — the user was losing the structured card whenever they
// closed the tool trace). Built with `createElement` + `textContent`
// only — no `innerHTML` / DOMPurify pass, mirroring the existing
// tool-bubble detail line at chat.js:634-642.
//
// The card is tracked on `assistantEl._weatherCards` so
// `applyMarkdown` can re-insert it after the per-tick `innerHTML = ""`
// reset (the card lives as a direct child of the bubble, not inside
// any container that `applyMarkdown` re-mounts).
function renderWeatherWidget(parentEl, data, mode) {
  if (!parentEl || !messagesEl.contains(parentEl)) return null;
  // Walk up to the enclosing tool `<details>` so the card can be
  // inserted as a SIBLING of the trace, not as a child. The
  // selector is intentionally broad (entry, legacy tool-usage, and
  // the inner `.chat-tool-bubble` div from older layouts) so a
  // back-compat alias or a stale `chat.js` call site still finds
  // the bubble. The literal substring
  // `parentEl.closest("details.chat-message__tool-usage")` is what
  // the static_assets tests assert on; keep it as the FIRST token
  // on its own line so the substring stays byte-for-byte.
  const details = parentEl.closest("details.chat-message__tool-usage")
    || parentEl.closest("details.chat-message__tool-entry")
    || parentEl.closest(".chat-tool-bubble");
  const assistantEl = details?.parentElement?.closest(".chat-assistant");
  if (!assistantEl) {
    // No enclosing assistant bubble — bail. Shouldn't happen for a
    // live tool bubble, but a test fixture could pass a detached one.
    return null;
  }
  // Idempotency: if a previous render already attached a card to
  // this assistant bubble (e.g. a session rehydration racing the
  // live stream), replace it in place rather than stacking
  // duplicates. The card is no longer the next sibling of the
  // tool-bubble div, so we look it up by tracked reference instead.
  const tracked = (assistantEl._weatherCards || []).find((c) => c && c.isConnected);
  if (tracked) tracked.remove();
  const location = data?.location || {};
  const current = data?.current || null;
  const days = pickWeatherDays(data, mode);

  const card = document.createElement("div");
  card.className = `chat-weather-card chat-weather-card--${mode}`;

  // Header line: city · as-of · date. Always present so the card is
  // scannable even when the forecast is empty (e.g. an unexpected
  // empty `forecast[]` from the upstream).
  const header = document.createElement("div");
  header.className = "chat-weather-card__header";
  const cityEl = document.createElement("span");
  cityEl.className = "chat-weather-card__city";
  cityEl.textContent = safeStr(location.name) || "—";
  header.appendChild(cityEl);
  const asOf = document.createElement("span");
  asOf.className = "chat-weather-card__asof";
  asOf.textContent = `· ${formatLocalTimestamp(safeStr(location.localtime))}`;
  header.appendChild(asOf);
  if (mode !== "current" && safeStr(location.localtime)) {
    const dateLabel = document.createElement("span");
    dateLabel.className = "chat-weather-card__date";
    const requested = safeStr(data.requested_date);
    dateLabel.textContent = requested
      || formatDayShort(safeStr(location.localtime), safeStr(location.timezone));
    header.appendChild(dateLabel);
  }
  card.appendChild(header);

  // Hero block: only in current mode. Skipped for historical / pure
  // forecast queries where we don't have a now-cast — the days strip
  // tells the whole story there.
  if (mode === "current" && current) {
    const hero = document.createElement("div");
    hero.className = "chat-weather-card__hero";
    const iconEl = document.createElement("span");
    iconEl.className = "chat-weather-card__icon";
    iconEl.textContent = conditionEmoji(safeNum(current.condition_code));
    hero.appendChild(iconEl);
    const body = document.createElement("div");
    body.className = "chat-weather-card__hero-body";
    const tempEl = document.createElement("div");
    tempEl.className = "chat-weather-card__temp";
    tempEl.textContent = `${safeNum(current.temp_c)} °C`;
    body.appendChild(tempEl);
    const condEl = document.createElement("div");
    condEl.className = "chat-weather-card__condition";
    condEl.textContent = safeStr(current.condition) || "—";
    body.appendChild(condEl);
    hero.appendChild(body);
    // Meta row beneath the hero: feels-like, humidity, UV.
    // Wind gets its own dedicated row below — it's the second-most-
    // asked field after the temperature and visually combining it
    // with humidity/UV made it easy to miss.
    const metaEl = document.createElement("div");
    metaEl.className = "chat-weather-card__meta";
    const feelsItem = makeMetaItem("Ressenti", `${safeNum(current.feels_like_c)} °C`);
    if (feelsItem) metaEl.appendChild(feelsItem);
    if (current.humidity) {
      metaEl.appendChild(makeMetaItem("Humidité", `${safeNum(current.humidity)} %`));
    }
    if (current.uv) {
      metaEl.appendChild(makeMetaItem("UV", String(safeNum(current.uv))));
    }
    if (current.pressure_mb) {
      metaEl.appendChild(makeMetaItem("Pression", `${safeNum(current.pressure_mb)} hPa`));
    }
    card.appendChild(hero);
    if (metaEl.childElementCount > 0) card.appendChild(metaEl);

    // Dedicated wind row — visually prominent so a glance tells the
    // user the conditions include wind speed and direction. The
    // arrow rotates to match the compass heading.
    if (current.wind_kmh) {
      const windEl = document.createElement("div");
      windEl.className = "chat-weather-card__wind";
      const windIcon = document.createElement("span");
      windIcon.className = "chat-weather-card__wind-icon";
      windIcon.textContent = "\u{1F32C}"; // 🌬
      windEl.appendChild(windIcon);
      const dir = safeStr(current.wind_dir);
      if (dir && cardinalToDegrees(dir) != null) {
        const arrow = document.createElement("span");
        arrow.className = "chat-weather-card__wind-dir";
        arrow.textContent = "\u2191"; // ↑
        arrow.setAttribute("style", `transform: rotate(${cardinalToDegrees(dir)}deg); display:inline-block;`);
        windEl.appendChild(arrow);
      }
      const valEl = document.createElement("span");
      valEl.className = "chat-weather-card__wind-value";
      valEl.textContent = `${safeNum(current.wind_kmh)} km/h`;
      windEl.appendChild(valEl);
      if (dir) {
        const cardinal = document.createElement("span");
        cardinal.className = "chat-weather-card__wind-cardinal";
        cardinal.textContent = dir;
        windEl.appendChild(cardinal);
      }
      card.appendChild(windEl);
    }
  }

  // Day strip: always shown (up to 3 days) when forecast[] is non-empty.
  // Even in historical mode the strip renders the single matching day so
  // the layout doesn't shift between modes.
  if (days.length > 0) {
    const strip = document.createElement("div");
    strip.className = "chat-weather-card__days";
    for (const day of days) {
      const cell = document.createElement("div");
      cell.className = "chat-weather-card__day";
      const label = document.createElement("div");
      label.className = "chat-weather-card__day-label";
      label.textContent = formatDayShort(safeStr(day.date), safeStr(location.timezone));
      cell.appendChild(label);
      const dayIcon = document.createElement("div");
      dayIcon.className = "chat-weather-card__day-icon";
      dayIcon.textContent = conditionEmoji(safeNum(day.condition_code));
      cell.appendChild(dayIcon);
      const hi = document.createElement("div");
      hi.className = "chat-weather-card__day-hi";
      hi.textContent = `${safeNum(day.t_max_c)}° / ${safeNum(day.t_min_c)}°`;
      cell.appendChild(hi);
      const precip = document.createElement("div");
      const rainPct = safeNum(day.chance_of_rain);
      precip.className = "chat-weather-card__day-precip" + (rainPct >= 30 ? " chat-weather-card__day-precip--wet" : "");
      precip.textContent = rainPct > 0 ? `pluie ${rainPct}%` : "—";
      cell.appendChild(precip);
      strip.appendChild(cell);
    }
    card.appendChild(strip);
  }

  // Insert as a sibling of the tool trace <details>, before the
  // replay button so the visual flow reads: [prose/hint] → [tool
  // trace] → [weather card] → [🔊]. The card stays visible when the
  // tool trace is collapsed because it sits OUTSIDE the `<details>`.
  // Fall back to a plain appendChild if the replay button isn't
  // mounted yet (e.g. when called from a renderHistory pass before
  // `ensureReplayButton` has run on a freshly-rehydrated bubble).
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }
  // Track the card so `applyMarkdown`'s `innerHTML = ""` reset can
  // re-mount it after every streaming tick. The array grows with
  // each new tool call that has a widget; multiple cards in a
  // single assistant bubble (e.g. weather + calculate) stay in the
  // order they were rendered.
  if (!assistantEl._weatherCards) assistantEl._weatherCards = [];
  assistantEl._weatherCards.push(card);
  messagesEl.scrollTop = messagesEl.scrollHeight;
  return card;
}

// Build a single label + value pair for the meta row. Caller is
// responsible for not invoking this with a falsy underlying number —
// the truthy guards at the call site (`if (current.humidity) ...`)
// hide the row entirely when the field is missing or zero.
function makeMetaItem(label, value) {
  const wrap = document.createElement("span");
  wrap.className = "chat-weather-card__meta-item";
  const lbl = document.createElement("span");
  lbl.className = "chat-weather-card__meta-label";
  lbl.textContent = label;
  const val = document.createElement("span");
  val.className = "chat-weather-card__meta-value";
  val.textContent = value;
  wrap.appendChild(lbl);
  wrap.appendChild(val);
  return wrap;
}

// Map the WeatherAPI compass heading string ("N", "WSW", …) to degrees
// so the wind arrow can be rotated to face the actual wind direction.
// Returns null for unrecognised inputs (the arrow is omitted in that
// case, the speed still shows).
const CARDINAL_TO_DEG = {
  N: 0, NNE: 22.5, NE: 45, ENE: 67.5,
  E: 90, ESE: 112.5, SE: 135, SSE: 157.5,
  S: 180, SSW: 202.5, SW: 225, WSW: 247.5,
  W: 270, WNW: 292.5, NW: 315, NNW: 337.5,
};
function cardinalToDegrees(s) {
  return Object.prototype.hasOwnProperty.call(CARDINAL_TO_DEG, s)
    ? CARDINAL_TO_DEG[s]
    : null;
}

// Hide the assistant bubble that just emitted a tool call while the
// tool is running, so the user doesn't see the LLM's "let me check…"
// preamble stealing focus from the eventual widget. Original prose
// stays in the DOM (CSS only hides non-placeholder children) so a
// tool failure can unhide it without any state to roll back.
//
// Multiple chained tool calls are idempotent — calling this twice is
// a no-op once the placeholder exists. Removing it via `loading=false`
// restores visibility to whatever the LLM streamed in.
function setAssistantToolPending(assistantEl, loading) {
  if (!assistantEl) return;
  const placeholder = assistantEl.querySelector(".chat-message__tool-loading");
  if (loading) {
    // While tools run, the thinking must not dominate the bubble:
    // collapse the reasoning `<details>` (it stays visible as a pill
    // via the CSS exemption and can be re-expanded with one click).
    const reasoning = assistantEl.querySelector(".chat-message__reasoning");
    if (reasoning) reasoning.open = false;
    if (placeholder) return;
    assistantEl.classList.add("chat-message--tool-pending");
    const el = document.createElement("div");
    el.className = "chat-message__tool-loading";
    el.textContent = "Préparation de la réponse\u2026";
    assistantEl.appendChild(el);
    // Tracked so `applyMarkdown`'s innerHTML reset can re-mount it
    // while the pending state is active (cleared on the way out).
    assistantEl._toolLoadingEl = el;
    return;
  }
  assistantEl.classList.remove("chat-message--tool-pending");
  if (placeholder) placeholder.remove();
  assistantEl._toolLoadingEl = null;
}

// Walk up the DOM tree to find the assistant bubble that owns a
// tool bubble. With the tool trace now inlined inside the assistant
// bubble (see `appendToolBubble`), the assistant is the closest
// `.chat-assistant` ancestor.
function findAssistantBubble(el) {
  let cur = el?.parentElement;
  while (cur && !cur.classList?.contains("chat-assistant")) {
    cur = cur.parentElement;
  }
  return cur || null;
}

// Finalize the assistant bubble once its tool call has produced a
// weather widget:
//
//   1. Always unhide the children that `setAssistantToolPending` was
//      hiding during the tool run, so the prose streams back into
//      view once the tool settles.
//   2. If the prose is a short, single-line acknowledgment (typically
//      "Voici les informations demandées."), keep it as the answer —
//      the model already followed the prompt's instruction.
//   3. Otherwise replace the content with a small italic hint
//      pointing at the card. The full prose still lives in
//      localStorage so the LLM context and reloads aren't affected.
//
// Called from `resolveToolBubble` (rehydration / immediate) and from
// `streamReply`'s finally block (live stream — deferred to avoid
// clobbering tokens still in flight when the tool result lands).
function finalizeAssistantForToolResult(toolBubble, assistantEl) {
  // When called from `resolveToolBubble`, the tool trace is a
  // `<details>` wrapper; `assistantEl` is its closest `.chat-assistant`
  // ancestor. When called from `streamReply`'s finally block with the
  // raw `.chat-tool-bubble` div from a previous layout, fall back to
  // the upward walk.
  if (!assistantEl) {
    assistantEl = findAssistantBubble(toolBubble);
  }
  if (!assistantEl) return;
  setAssistantToolPending(assistantEl, false);
  const text = (assistantEl.textContent || "").trim();
  // "Short" = non-empty, single line, ≤ 120 chars. The threshold is
  // intentionally generous — anything that fits comfortably on one
  // line is kept so the user sees a real acknowledgment.
  const isShort = text.length > 0 && text.length <= 120 && !text.includes("\n");
  if (isShort) {
    messagesEl.scrollTop = messagesEl.scrollHeight;
    return;
  }
  assistantEl.classList.add("chat-message--weather-replaced");
  // Decision C from the tool-footer plan: when the prose has been
  // replaced by a renderable widget (today: only the weather card),
  // mark the bubble as "widget-only" so CSS hides the 🔊 TTS
  // replay button. There is no prose to speak. The class is
  // renderable-tool-agnostic so future widgets get the same
  // treatment automatically.
  assistantEl.classList.add("chat-message--widget-only");
  // The weather card IS the answer, so the assistant's prose
  // (preamble + ack) has to go. We can't blindly wipe every child
  // any more — the bubble now hosts the inlined tool trace
  // `<details>`, the weather card itself, and the replay button.
  // Collect the children to keep, then drop the rest.
  const keep = new Set();
  for (const child of Array.from(assistantEl.children)) {
    if (child.classList?.contains("chat-message__tool-usage")
        || child.classList?.contains("chat-weather-card")
        || child.classList?.contains("chat-message-replay")) {
      keep.add(child);
    }
  }
  for (const child of Array.from(assistantEl.children)) {
    if (!keep.has(child)) assistantEl.removeChild(child);
  }
  const hint = document.createElement("span");
  hint.className = "chat-message__weather-hint";
  hint.textContent = "\u{1F324} Détails ci-dessous.";
  // Insert the hint directly before the weather card so the visible
  // flow reads: [tool trace] → ["Détails ci-dessous."] → [weather
  // card] → [🔊]. The user explicitly asked for the card to come
  // after the hint — appending at the end would push the card above
  // the hint, which inverts the contract. Falls back to appendChild
  // when no card is present (the hint then sits just above the 🔊).
  const card = assistantEl.querySelector(".chat-weather-card");
  if (card) {
    assistantEl.insertBefore(hint, card);
  } else {
    assistantEl.appendChild(hint);
  }
  messagesEl.scrollTop = messagesEl.scrollHeight;
}

// Best-effort parse of a `tool_result` content payload into a structured
// weather object. Returns `null` when the payload is missing, malformed,
// or doesn't look like the `get_weather` shape — callers fall back to the
// summary-only rendering in that case. Wrapped in try/catch because the
// content string is server-generated JSON and we never want a parse
// failure to throw out of `resolveToolBubble`.
//
// Wire shape: the weather agent wraps its payload as
//   {"ok": true, "data": {"location": {...}, "current": {...}, "forecast": [...]}, "source": "...", "fetched_at": "..."}
// We accept both the wrapped (current SSE `tool_result` content) and the
// unwrapped (caller-side / test fixture) shapes so the parser stays
// robust against future refactors that drop the envelope.
function parseWeatherPayload(content) {
  if (!content) return null;
  let parsed;
  try {
    parsed = JSON.parse(String(content));
  } catch (_e) {
    return null;
  }
  if (!parsed || typeof parsed !== "object") return null;
  const inner = (parsed.data && typeof parsed.data === "object")
    ? parsed.data
    : parsed;
  if (!inner.location || typeof inner.location !== "object") return null;
  return inner;
}

function truncateSummary(s) {
  if (!s) return "";
  const str = String(s);
  return str.length > 120 ? str.slice(0, 117) + "…" : str;
}

// ---- Models ----------------------------------------------------------------

// Fetch /v1/agents on Discussion mount and surface a hint banner
// when at least one agent is wired up. Hidden when the list is empty
// or the server returns 404 (agents disabled). Failures are
// swallowed silently — the chat is the primary surface, the banner
// is cosmetic.
async function loadAgentsBanner() {
  if (!agentsBannerEl) return;
  try {
    const r = await fetch("/v1/agents", { cache: "no-store" });
    if (!r.ok) {
      agentsBannerEl.hidden = true;
      return;
    }
    const body = await r.json();
    const agents = Array.isArray(body?.data) ? body.data : [];
    if (agents.length === 0) {
      agentsBannerEl.hidden = true;
      return;
    }
    if (agentsBannerNamesEl) {
      agentsBannerNamesEl.textContent = agents.map((a) => a.name).join(", ");
    }
    agentsBannerEl.hidden = false;
  } catch (_e) {
    agentsBannerEl.hidden = true;
  }
}

// `loadModels()` is no longer a network call. The model list now
// arrives inside the `GET /api/features` response (as the
// `llm_models` field — see `http/features.rs`); the chat dropdown
// reads it from the feature registry. Two consequences:
//
//   1. This function is synchronous and safe to call from a feature
//      subscriber — no `await` round-trips, no race against
//      `app-shell-mounted`.
//   2. A slow / unreachable Ollama no longer blocks the dropdown
//      paint: `/api/features` bounds the upstream fetch with
//      `UPSTREAM_MODELS_TIMEOUT` (3s) and collapses to
//      `[default_model]` on any failure, so the dropdown still has
//      one usable entry when features resolve.
//
// The `disabled` toggle (hide form, show "disabled" notice when
// LLM is off) is still owned by `loadModels` — that path doesn't
// depend on the upstream at all, it just keys on `feature("llm")`.
function loadModels() {
  // Toggle the visible / hidden state of the form based on whether
  // the LLM proxy is wired. This is the only "feature disabled"
  // gate in the chat UI: when `llm: false` the form goes away and
  // the user sees the `#chat-disabled-notice`. When `llm: true`
  // the form comes back regardless of how many models the upstream
  // actually served (the server-side fallback always returns at
  // least `[default_model]`).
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
    statusEl.textContent = "disabled";
    statusEl.className = "status idle";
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
  // Refresh the pill so a previous "disabled" state disappears.
  renderStatus();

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
  // Restore the user's last selection so a fresh page load lands
  // on the model they were already using, instead of jumping back
  // to the first entry of the list. A stale id (saved model no
  // longer served by the backend) is silently ignored — the
  // browser falls back to the first appended <option>, and the
  // next `change` event will overwrite the stale entry with
  // whatever the user picks.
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
  // First successful load wires the change listener so every
  // future pick is persisted. The `_wired` guard makes the wire
  // idempotent across `loadModels` re-runs (visibility refresh,
  // error retry, etc.).
  if (!_modelChangeWired && modelEl.addEventListener) {
    _modelChangeWired = true;
    modelEl.addEventListener("change", () => {
      saveSelectedModel(modelEl.value);
    });
  }
  modelsLoaded = true;
}

// ---- Streaming reply -------------------------------------------------------
//
// ---- User geolocation ------------------------------------------------------
//
// The user opts in to sharing their approximate location once via the
// `Share location` button in the form footer. After that, every LLM
// turn prepends an ephemeral system message carrying the cached
// `lat,lon` + accuracy + capture time. The block is rebuilt on every
// request (timestamp, age) but only re-acquired from the browser when
// the cache is stale (> 7 days) or the user clicks Refresh / Forget.
//
// The block is never persisted to `localStorage` session history — see
// the comment at the `messages.unshift(locBlock)` call site.

/// Build the ephemeral location system message for this turn, or
/// `null` when sharing is disabled or no position is cached.
///
/// The cache is refreshed once per UI load by `refreshLocationOnBoot`
/// (silent — browser permission was granted on the original opt-in),
/// so we trust whatever is in `localStorage` at message-build time.
/// Long sessions where the user has not moved the page still rely on
/// the boot-time fix; the "captured X ago" phrase in the message body
/// lets the LLM flag obvious staleness.
function maybeBuildLocationBlock() {
  if (!loadLocationEnabled()) return null;
  const cached = loadCachedLocation();
  if (!cached) return null;
  return {
    role: "system",
    content: formatLocationMessage(cached),
  };
}

// ---- Browser timezone ------------------------------------------------------
//
// The user can opt in to forwarding their IANA timezone to the LLM
// from the Advanced drawer. The block is ephemeral (sent on each
// request, never persisted into the session history) so a flight
// across timezones picks up the new zone on the very next turn
// without any bookkeeping on our side.
//
// The IANA name is recomputed at message-build time from
// `Intl.DateTimeFormat().resolvedOptions().timeZone` rather than
// cached, because that value reflects the *system* timezone — which
// the user can change (travel, daylight saving, manual override)
// between page loads. We do cache the "current local time" snapshot
// in the message body so the LLM has a usable timestamp without
// having to call `get_datetime` first; the marker prefix matches
// `USER_TIMEZONE_MARKER` on the Rust side so the admin kill-switch
// (`LLM_ALLOW_USER_TIMEZONE=false`) can drop the block before it
// reaches the upstream model.

/// Detect the browser's IANA timezone, or `null` when unavailable.
///
/// `Intl.DateTimeFormat` is available in every modern browser; on
/// exotic runtimes (very old Safari, some embedded WebViews) the
/// resolved timezone can come back as `undefined` or an empty string.
/// We treat both as "no timezone" so the toggle quietly does nothing
/// rather than sending `"UTC"` to a user who actually has a real
/// zone but whose browser refused to disclose it.
function detectBrowserTimezone() {
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (typeof tz !== "string" || !tz) return null;
    return tz;
  } catch (_e) {
    return null;
  }
}

function loadTimezoneEnabled() {
  // Same boolean string convention as `loadLocationEnabled` — "true"
  // means on, anything else (including absence) means off.
  try { return lsGet(TIMEZONE_ENABLED_KEY) === "true"; }
  catch (_) { return false; }
}

function setTimezoneEnabled(enabled) {
  if (enabled) lsSet(TIMEZONE_ENABLED_KEY, "true");
  else lsSet(TIMEZONE_ENABLED_KEY, "false");
}

/// Render the cached IANA name into the body of an ephemeral system
/// message. The marker prefix MUST stay at the start so the server's
/// defensive strip can match it. The `now` parameter is overridable
/// for unit tests.
function formatTimezoneMessage(tz, now = new Date()) {
  // `Intl.DateTimeFormat` with `timeZoneName: "shortOffset"` yields
  // strings like "GMT+1" or "GMT-05:00"; we want the colon-bearing
  // form so the LLM has a deterministic shape to parse. Falling back
  // to the long name (e.g. "Central European Summer Time") keeps the
  // message informative even on browsers that do not implement
  // `shortOffset`.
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
  // Snapshot the local time in the user's zone so the LLM has an
  // instant to anchor on without calling `get_datetime`. The marker
  // paragraph below tells it to prefer the tool when it needs an
  // authoritative answer.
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

/// Build the ephemeral timezone system message for this turn, or
/// `null` when sharing is disabled or the browser refused to disclose
/// a zone. Mirrors `maybeBuildLocationBlock` so the two opt-ins are
/// symmetric.
function maybeBuildTimezoneBlock() {
  if (!loadTimezoneEnabled()) return null;
  const tz = detectBrowserTimezone();
  if (!tz) return null;
  return {
    role: "system",
    content: formatTimezoneMessage(tz),
  };
}

/// Update the Advanced-panel timezone control from the current
/// toggle + detected zone. Defensive about missing elements so an
/// older `index.html` does not crash the rest of the chat boot path.
function renderTimezoneUi() {
  if (timezoneToggleEl) {
    timezoneToggleEl.checked = loadTimezoneEnabled();
  }
  if (timezoneStatusEl) {
    const tz = detectBrowserTimezone();
    if (tz) {
      timezoneStatusEl.textContent = `Detected: ${tz}`;
    } else {
      timezoneStatusEl.textContent =
        "Browser did not disclose a timezone — toggle has no effect.";
    }
  }
}

/// Plan 1791267136806 §7.10: paint the Memory opt-in toggle from
/// the cached `memory_enabled` flag. The metadata list is
/// populated separately by `refreshMemoryList` so the spinner
/// state is observable while the request is in flight.
function renderMemoryUi() {
  if (memoryToggleEl) {
    memoryToggleEl.checked = !!getMemoryEnabled();
  }
}

/// Click handler for `#chat-timezone-toggle`. The persisted flag is
/// read at message-build time so a reload picks up the latest choice
/// without any further bookkeeping.
///
/// The server-side preference row is atomic, so the PUT body
/// always carries the *current* location flag alongside the
/// freshly-clicked timezone flag — `acquireCurrentPreferenceFlags()`
/// returns the cached state populated by `loadPreferencesFromServer`
/// at boot, falling back to localStorage when the boot fetch has
/// not resolved yet.
function handleTimezoneToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    !!timezoneToggleEl?.checked,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
}

/// Plan 1791267136806 §7.10: click handler for `#chat-memory-toggle`.
/// Same contract as the location / timezone toggles — `acquireCurrentPreferenceFlags`
/// returns the cached state populated by `loadPreferencesFromServer`
/// at boot, and the PUT body carries the *full* sextuple so the
/// server-side atomic-replace doesn't accidentally flip the other
/// five preferences.
function handleMemoryToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    !!memoryToggleEl?.checked,
  );
  // Repaint the metadata list — flipping the toggle on triggers a
  // fresh fetch so the "Loading stored memories…" placeholder is
  // replaced with the actual rows (or the empty state).
  refreshMemoryList();
}

/// Fetch the metadata-only list of memories and paint it into
/// `#chat-memory-list`. Mirrors the auto-prompt block shape (one
/// `<li>` per row with the `subject predicate` label) so the user
/// sees what the LLM is reasoning over. Per-row Forget action is a
/// follow-up — plan §8 reserves the full editor for v2.
async function refreshMemoryList() {
  if (!memoryListEl) return;
  try {
    const resp = await fetch("/api/memories", {
      credentials: "same-origin",
      cache: "no-store",
      headers: window.nagentAuth?.csrfHeaders?.() || {},
    });
    if (!resp.ok) {
      // 401 = anonymous on an auth-enabled server; 404 = the route
      // is not mounted (memory feature off). Either way the list
      // collapses to "Memory is disabled." so the user is not
      // surprised by a spinner that never resolves.
      if (resp.status !== 401 && resp.status !== 404) {
        console.warn("memories fetch failed:", resp.status);
      }
      memoryListEl.innerHTML = "";
      const li = document.createElement("li");
      li.className = "chat-memory-list-empty";
      li.textContent = "Memory subsystem disabled or unavailable.";
      memoryListEl.appendChild(li);
      return;
    }
    const body = await resp.json();
    const rows = Array.isArray(body?.data) ? body.data : [];
    memoryListEl.innerHTML = "";
    if (rows.length === 0) {
      const li = document.createElement("li");
      li.className = "chat-memory-list-empty";
      li.textContent = "No stored memories yet — the LLM will offer to remember durable facts as you share them.";
      memoryListEl.appendChild(li);
      return;
    }
    for (const r of rows) {
      const li = document.createElement("li");
      li.className = "chat-memory-list-row";
      li.dataset.memoryId = r.id || "";
      const label = document.createElement("span");
      label.className = "chat-memory-list-label";
      label.textContent = `${r.subject || "?"} · ${r.predicate || "?"} (${r.source_kind || "user_stated"})`;
      li.appendChild(label);
      if (r.tags) {
        const tags = document.createElement("span");
        tags.className = "chat-memory-list-tags";
        tags.textContent = ` ${r.tags}`;
        li.appendChild(tags);
      }
      // Forget action (per-row). The plan §2.3 sets the LLM-side
      // memory_forget tool as destructive-but-confirmable; the
      // SPA just needs a plain DELETE so we surface a confirm()
      // before issuing it. Encryption is per-row (no plaintext
      // ever leaves the auto-prompt block), so the "delete" is
      // just a row removal.
      const forget = document.createElement("button");
      forget.type = "button";
      forget.className = "ghost";
      forget.textContent = "Forget";
      forget.addEventListener("click", async () => {
        if (!(await window.nagentConfirm("Forget this stored memory?"))) return;
        try {
          const r2 = await fetch(
            `/api/memories/${encodeURIComponent(li.dataset.memoryId)}`,
            {
              method: "DELETE",
              credentials: "same-origin",
              headers: window.nagentAuth?.csrfHeaders?.() || {},
            },
          );
          if (!r2.ok) {
            if (r2.status === 404) {
              // Already gone (race) — repaint and call it good.
              refreshMemoryList();
              return;
            }
            if (r2.status !== 401) {
              console.warn("memory forget failed:", r2.status);
            }
            return;
          }
          refreshMemoryList();
        } catch (e) {
          console.warn("memory forget error:", e);
        }
      });
      li.appendChild(forget);
      memoryListEl.appendChild(li);
    }
  } catch (e) {
    console.warn("memories fetch error:", e);
  }
}

/// Update every geolocation control from the current cache + toggle.
/// Called on boot, after every successful fetch, and on toggle /
/// refresh / forget clicks. Kept defensive about missing elements so
/// an older `index.html` doesn't crash the rest of the chat.
function renderLocationUi() {
  const cached = loadCachedLocation();
  const enabled = loadLocationEnabled();
  const inSecureContext = (typeof window !== "undefined"
    && window.isSecureContext !== false);

  if (locationShareBtn) {
    if (!inSecureContext) {
      // Insecure context (plain-HTTP LAN): the browser would refuse
      // the geolocation call. Hide the opt-in entirely instead of
      // looking broken; the user can still enable HTTPS / localhost.
      locationShareBtn.hidden = true;
      locationShareBtn.title =
        "Geolocation requires HTTPS or localhost";
    } else if (cached) {
      // A position is already cached — the pill in the header takes
      // over as the entry point.
      locationShareBtn.hidden = true;
    } else {
      locationShareBtn.hidden = false;
      locationShareBtn.title =
        "Share your approximate location with the LLM";
    }
  }

  const hasLoc = !!cached;
  if (locationPill) locationPill.hidden = !hasLoc;
  if (locationAdvBox) locationAdvBox.hidden = !hasLoc;

  if (hasLoc) {
    const acc = Math.max(0, Math.round(cached.accuracy));
    const ageText = formatRelativeTime(Date.now() - cached.timestamp);
    if (locationPillText) {
      locationPillText.textContent = `±${acc} m · ${ageText} ago`;
    }
    if (locationStatusEl) {
      const captured = new Date(cached.timestamp)
        .toISOString().replace(/\.\d{3}Z$/, "Z");
      locationStatusEl.textContent =
        `Last updated: ${captured} · ±${acc} m · ${ageText} ago`;
    }
  }

  if (locationToggleEl) {
    locationToggleEl.checked = enabled;
    locationToggleEl.disabled = !hasLoc;
  }
}

/// Click handler for `#chat-location-share`. Asks the browser for a
/// fresh position, caches it, flips the enabled flag, and refreshes
/// the UI. Surfaces errors inline via the advanced status text so
/// the user knows why nothing happened.
///
/// Persists the location flag through the server-side preferences
/// row (the localStorage mirror is updated by `savePreferencesToServer`
/// so a slow PUT never blocks the toggle paint).
async function handleShareLocationClick() {
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      true, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
    renderLocationUi();
  } catch (err) {
    // GeolocationPositionError codes map cleanly to user-facing text;
    // the message field is set by us in the API-unavailable branch.
    const code = err?.code;
    let msg = err?.message || String(err);
    if (code === 1) msg = "Permission denied";
    else if (code === 2) msg = "Position unavailable";
    else if (code === 3) msg = "Geolocation timed out";
    if (locationStatusEl) {
      locationStatusEl.textContent = `Could not share location: ${msg}`;
    }
  }
}

/// Click handler for the advanced-panel toggle. Disabling the toggle
/// preserves the cache so the user can re-enable without re-granting
/// browser permission; "Forget my location" is the destructive path.
///
/// Persists through the server-side preferences row so the choice
/// survives a browser switch / private-browsing session / profile
/// reset (the previous localStorage-only storage lost all three).
function handleLocationToggleChange() {
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    !!locationToggleEl?.checked,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
  renderLocationUi();
}

/// Click handler for `Refresh my location`. Same as the initial opt-in
/// but bypasses the cache check and updates the UI eagerly.
async function handleLocationRefreshClick() {
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      true, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
    if (locationToggleEl) locationToggleEl.checked = true;
    renderLocationUi();
  } catch (err) {
    if (locationStatusEl) {
      locationStatusEl.textContent =
        `Refresh failed: ${err?.message || err}`;
    }
  }
}

/// Click handler for `Forget my location`. Wipes the cache and the
/// enabled flag; the next turn does not get a location block.
function handleLocationForgetClick() {
  clearCachedLocation();
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    false, flags.timezone, flags.reply_language,
    flags.additional_instructions, flags.temperature,
    flags.memory_enabled,
  );
  if (locationToggleEl) locationToggleEl.checked = false;
  renderLocationUi();
}

/// Page-load refresh: if the user opted in previously, ask the
/// browser for a fresh position (no UI prompt — permission was
/// granted on the original opt-in). The result overwrites the cache
/// so a different day / different place reload always starts from
/// the user's current location rather than last week's. Permission
/// revoked / denied in the meantime clears the toggle and the cache
/// so the UI matches reality on the next render. The server-side
/// preferences row is left untouched — a permission change on this
/// device does NOT echo back to the server, only the user's explicit
/// toggle click does.
async function refreshLocationOnBoot() {
  if (!loadLocationEnabled()) return;
  try {
    const loc = await getLocation();
    saveCachedLocation(loc);
  } catch (_err) {
    // `getLocation` rejects with PERMISSION_DENIED (1) if the user
    // revoked the grant in browser settings, or with
    // POSITION_UNAVAILABLE / TIMEOUT if the device cannot produce a
    // fix. In every case the safe behaviour is to stop pretending
    // we have location: clear the toggle and the cache, then let
    // `renderLocationUi` hide the controls.
    clearCachedLocation();
    const flags = acquireCurrentPreferenceFlags();
    savePreferencesToServer(
      false, flags.timezone, flags.reply_language,
      flags.additional_instructions, flags.temperature,
      flags.memory_enabled,
    );
  }
  renderLocationUi();
}

/// Navigate from the header `#chat-location-pill` to the Settings tab's
/// "Privacy & context" section. Used to be an `Advanced`-disclosure
/// open + scroll; since the Settings tab rework, the location controls
/// live under `#settings-privacy` (plan: settings-tab-rework), so the
/// pill becomes a shortcut to that section. After the llama.cpp-style
/// settings shell landed, "Privacy" is its own rail button; we ask
/// `__nagentMode.showSettingsSection` to activate it, then fall back
/// to a button click + scroll for builds that still ship the old
/// flat layout. The mode flip itself is the `mode-settings-btn`
/// click so the rest of the UI still observes a real `modechange`
/// event (chat.js listeners gate on it to tear down Discussion-mode
/// resources).
function openAdvancedForLocation() {
  const settingsBtn = document.getElementById("mode-settings-btn");
  if (settingsBtn) settingsBtn.click();
  if (window.__nagentMode?.showSettingsSection) {
    window.__nagentMode.showSettingsSection("privacy");
    return;
  }
  const privacy = document.getElementById("settings-privacy");
  if (privacy) privacy.scrollIntoView({ block: "start", behavior: "smooth" });
}

// `streamReply(sessionId, userText, opts)` runs the LLM request bound
// to a specific session. The session id is captured at call time and
// used for every read/write — never re-read from `activeSessionId()` —
// so a mid-flight session switch can't route the assistant bubble or
// its persisted entry into the wrong conversation.
//
// `opts.attachmentsHint` is an optional ephemeral system block that
// lists the documents the user just uploaded on this turn. The hint
// travels in the request payload for this turn only and is never
// written back to `loadHistory` (same rule as the location / timezone
// blocks below); the persisted `attachments` array on the user
// message record is what drives bubble re-render on history
// hydration.

async function streamReply(sessionId, userText, opts = {}) {
  // SEV 2 fix: mint (or reuse) the server-bound chat session id.
  // The first request on every page load triggers the POST. The
  // returned id is cached in localStorage so subsequent requests
  // skip the round trip. A 403 from any documents /
  // chat-completions endpoint triggers a re-mint via
  // `refreshServerSessionId()`.
  const serverSid = await getServerSessionId();
  // Build the request from the captured history (the user turn was
  // already appended by `submitUserTurn`, so the last entry IS the
  // new user message — we re-include it explicitly so we don't depend
  // on history-load timing).
  const history = loadHistory(sessionId);
  const last = history[history.length - 1];
  const tailIsUserTurn = Boolean(last && last.role === "user");
  if (!tailIsUserTurn && userText == null) return; // nothing to reply to
  const earlier = tailIsUserTurn ? history.slice(0, -1) : history;

  const model = modelEl.value || undefined;
  const assistantEl = appendBubble("assistant", "", {
    persist: false, model, markdown: true, sessionId,
  });
  // Mark the bubble as actively streaming so the per-bubble replay
  // button (and any other "finished reply" affordance) stays hidden
  // until the reply is fully rendered. The flag is dropped in the
  // `finally` block of `streamReply` once the SSE stream ends.
  assistantEl.classList.add("chat-message--streaming");
  // Render an inline bouncing-dots loader inside the assistant bubble
  // while we wait for the LLM's first token. Without this, the bubble
  // sits empty during the Ollama cold start (sometimes 30s+ on a
  // freshly-pulled model) and looks like a frozen UI. The first delta
  // below clears the loader before any text is written.
  //
  // We use `appendChild` (NOT `innerHTML =`) so the replay button
  // `appendBubble` just attached isn't destroyed by overwriting the
  // bubble's innerHTML.
  const loader = document.createElement("span");
  loader.className = "chat-loader";
  loader.setAttribute("role", "status");
  loader.setAttribute("aria-label", "Loading response");
  loader.innerHTML = '<span class="dot"></span>'
    + '<span class="dot"></span>'
    + '<span class="dot"></span>';
  assistantEl.appendChild(loader);

  const controller = new AbortController();
  inflight = { controller, assistantEl, model, sessionId };
  setStreamingUi(true);
  setStreamState({ text: "Loading model…", cls: "loading" });
  // In chat mode we don't keep listening while the LLM responds:
  // the user has nothing to add until the reply is done, and an open
  // mic just burns CPU and risks accidental utterances being sent as
  // a follow-up turn. They can click Record again afterwards. We call
  // this after `setStreamState` so the chat pill (priority) doesn't
  // briefly flash the audio idle status during the teardown.
  // `audioCapture` may be null if the user is in Transcript mode
  // (the Discussion shell is unmounted) — guard so a mode switch
  // during an in-flight reply does not crash.
  audioCapture?.stop();

  // TTS: lazily create the player on the first turn so the
  // AudioContext is created from a user-gesture path (we cannot
  // construct it here because `streamReply` may be called as a
  // queued continuation that started before any user input — e.g.
  // a voice transcript from `Ctrl+Shift+D`). The first toggle /
  // first Test-button click has already created the context by the
  // time the user lands here. If TTS is disabled at boot, this is
  // a no-op and `feed` never gets called.
  const ttsSettings = getTtsSettings();
  const tts = ttsSettings.enabled ? getOrCreateTtsPlayer() : null;
  // Honor the user's `stopOnSend` preference: when a new turn
  // starts while audio from the previous reply is still playing,
  // cut it off so the new reply isn't drowned out by the old one.
  if (tts && ttsSettings.stopOnSend) tts.stopAll();

  // `toWireMessages` (chat-fork-core.js) projects the persisted
  // history onto the wire shape AND repairs the tool-call pairing:
  // an assistant `tool_calls[]` not answered by the following `tool`
  // records (e.g. a fork cut at the assistant bubble) would make
  // strict upstreams reject the whole request with 400 code 3230.
  const messages = [
    ...(systemEl.value.trim()
      ? [{ role: "system", content: systemEl.value.trim() }]
      : []),
    ...toWireMessages(earlier),
    { role: "user", content: userText != null ? userText : last.content },
  ];
  // The location block is *ephemeral*: it travels only in the
  // request payload for this turn and is never written back to the
  // session history (`h.push(...)` below intentionally omits it).
  // This keeps the visible chat log free of system noise and means a
  // follow-up turn in a future session starts with no location
  // unless the user re-consented.
  const locBlock = maybeBuildLocationBlock();
  if (locBlock) messages.unshift(locBlock);
  // Same ephemerality rule as the location block: the timezone is
  // recomputed on every turn (system clock may have changed since
  // the last request) and never persisted into the session history.
  // Inserted AFTER the location block so the admin system prompt and
  // the location block both stay ahead of it; `unshift` in the same
  // order keeps the most-recently-added block at index 0.
  const tzBlock = maybeBuildTimezoneBlock();
  if (tzBlock) messages.unshift(tzBlock);
  // Ephemeral attachments hint (composer's staged documents).
  // Travels only on this turn's request and is intentionally
  // absent from `loadHistory` — the persisted `attachments`
  // array on the user message is what drives bubble re-render
  // on reload, so the LLM still knows the docs are available
  // via `read_document` even though the hint is gone. Inserted
  // AFTER location + timezone so the privacy-flavoured blocks
  // remain at the very top.
  if (opts.attachmentsHint) {
    messages.unshift({ role: "system", content: opts.attachmentsHint });
  }
  const body = { messages, stream: true };
  const temperature = parseFloat(tempEl.value);
  if (Number.isFinite(temperature)) body.temperature = temperature;
  if (model) body.model = model;

  let accumulated = "";
  // Reasoning trace accumulator. Declared next to `accumulated`
  // (NOT inside the `try`) because the `finally` block persists it
  // into history — a `let` inside the `try` would throw
  // ReferenceError there on the first reasoning-free turn.
  let accumulatedReasoning = "";
  // `finalSource` is the text persisted into history at the end of
  // the turn. On a clean stream it equals `accumulated` (raw markdown
  // source, so reloads re-render with the same vendor libraries). On
  // an abort with no tokens, or a non-abort error, it is overwritten
  // below to match whatever the live bubble ended up showing — that
  // way a page reload reproduces what the user just saw, instead of
  // surfacing a stale "here's the partial markdown source" entry.
  let finalSource = "";
  // First-token arrival switches the pill from "Loading model…" to
  // "Streaming…"; the same `connecting` class keeps the spinner
  // animated so the user keeps getting live feedback.
  let streamingStarted = false;
  try {
    const resp = await fetch("/v1/chat/completions", {
      method: "POST",
      // `RequireAuth` rejects every state-changing request that
      // does not carry the per-session CSRF token. `csrfHeaders()`
      // returns `undefined` when the session is gone, which the
      // HeadersInit spread below silently drops (rather than
      // setting the header to the string "undefined").
// `X-Chat-Session-Id` propagates the **server-bound** chat
        // session id (SEV 2 fix). The browser mints this via
        // `POST /v1/chat/session` and caches the returned UUID
        // in localStorage; the server verifies the binding
        // against `chat_sessions.user_id` on every request so
        // a user cannot reach another user's docs by forging
        // the header. The id is captured at request start
        // (see `inflight.sessionId`) so a session switch
        // mid-stream does not confuse the server.
        headers: {
          "Content-Type": "application/json",
          "X-Chat-Session-Id": serverSid,
          ...window.nagentAuth?.csrfHeaders(),
        },
      body: JSON.stringify(body),
      signal: controller.signal,
    });
    if (!resp.ok) {
      const errBody = await resp.text().catch(() => "");
      throw new Error(`HTTP ${resp.status}: ${errBody || resp.statusText}`);
    }
    if (!resp.body) throw new Error("response has no body");

    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    // Track the current SSE event name so we can route `event:
    // tool_call` / `event: tool_result` to the tool-bubble layer
    // instead of the `data:` parser. The SSE spec accumulates `data:`
    // lines until a blank line, then dispatches the event named by
    // the most recent `event:` line (or `message` if absent).
    let currentEventName = "";
    // Reasoning vs content (R8 follow-up): the bubble displays the
    // model's *answer* in `delta.content` and the model's *thinking*
    // in `delta.reasoning` (qwen3.5 with reasoning, DeepSeek-R1, etc.).
    // Mixing the two streams produces the "stuck on reasoning" bug:
    // when every chunk has `content: ""` and only `reasoning` is
    // populated, the bubble fills with internal monologue and the
    // user never sees the actual answer (which may arrive later or
    // may have been truncated by a length cap).
    //
    // Reasoning goes into a collapsible `<details>` block above the
    // main answer; the visible reply is `delta.content` only. TTS
    // also reads only the answer so the user is not subjected to
    // out-loud chain-of-thought.
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let sep;
      while ((sep = buffer.indexOf("\n\n")) !== -1) {
        const raw = buffer.slice(0, sep);
        buffer = buffer.slice(sep + 2);
        currentEventName = "";
        let dataPayload = "";
        for (const line of raw.split("\n")) {
          if (!line) continue;
          if (line.startsWith(":")) continue; // SSE comment
          if (line.startsWith("event:")) {
            currentEventName = line.slice(6).trim();
            continue;
          }
          if (line.startsWith("data:")) {
            // Multi-line `data:` is concatenated with a single `\n`
            // per the SSE spec (lines arrive individually and the
            // parser joins them). We do NOT add a trailing newline
            // — the assembled string must be valid JSON for
            // `JSON.parse`, and trailing whitespace throws. JSON.parse
            // is called on `dataPayload.trim()` at the dispatch sites
            // below so multi-line payloads still round-trip cleanly.
            if (dataPayload.length > 0) dataPayload += "\n";
            dataPayload += line.slice(5).replace(/^ /, "");
            continue;
          }
          // Other fields (id:, retry:, …) are ignored.
        }
        if (currentEventName === "tool_call") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              appendToolBubble(sessionId, evt, assistantEl);
              setStreamState({ text: `Working…`, cls: "connecting" });
            } catch (e) {
              console.warn("tool_call parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "tool_result") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              resolveToolBubble(sessionId, evt);
            } catch (e) {
              console.warn("tool_result parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (currentEventName === "error") {
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              appendError(evt?.detail || evt?.error || "agent loop error");
            } catch (_e) {
              appendError("agent loop error");
            }
          }
          continue;
        }
        if (currentEventName === "round_paused") {
          // Plan 1791834996882: a gated call was refused. The
          // round is over — dim the latest user message, render a
          // "⏸ Waiting for approval" pill on it, and disable the
          // chat input until the user sends a decision message.
          // The matching `needs_approval` `tool_result` event was
          // already dispatched above; this event is purely a UI
          // signal that no more SSE frames are coming.
          if (dataPayload) {
            try {
              const evt = JSON.parse(dataPayload.trim());
              applyRoundPaused(evt);
            } catch (e) {
              console.warn("round_paused parse failed:", e, dataPayload);
            }
          }
          continue;
        }
        if (!dataPayload) continue;
        const payload = dataPayload.trim();
        if (payload === "[DONE]") { reader.cancel(); break; }
        try {
          const evt = JSON.parse(payload);
          // Reasoning vs content (R8 follow-up):
          // - `delta.content` is the visible answer the user wants
          //   to read.
          // - `delta.reasoning` is the model's chain-of-thought,
          //   surfaced by qwen3.5 (with reasoning on) and DeepSeek-R1.
          //
          // We deliberately do NOT treat reasoning as a fallback
          // for content: doing so displayed the model's internal
          // monologue as the reply and, when the answer was
          // truncated by a length cap, left the user staring at a
          // half-rendered bubble with no visible answer. Reasoning
          // is now routed to a collapsible `<details>` block above
          // the main bubble content.
          const deltaObj = evt?.choices?.[0]?.delta || {};
          const contentDelta = typeof deltaObj.content === "string"
            ? deltaObj.content
            : "";
          const reasoningDelta = typeof deltaObj.reasoning === "string"
            ? deltaObj.reasoning
            : "";
          if (reasoningDelta.length > 0) {
            accumulatedReasoning += reasoningDelta;
            // Lazily create the reasoning `<details>` block on the
            // first reasoning token. Collapsed by default so the
            // user sees only what the model actually answered; one
            // click expands it for the curious / for debugging
            // tool-call traces.
            if (!assistantEl.querySelector(".chat-message__reasoning")) {
              const details = document.createElement("details");
              details.className = "chat-message__reasoning";
              const summary = document.createElement("summary");
              summary.textContent = "Reasoning";
              details.appendChild(summary);
              const pre = document.createElement("pre");
              pre.className = "chat-message__reasoning-body";
              details.appendChild(pre);
              // Track on the element so `applyMarkdown`'s innerHTML
              // reset can re-mount the pill after every wipe.
              assistantEl._reasoningEl = details;
              // Insert at the very top of the bubble so the user
              // reads the answer first and expands the trace on
              // demand. (`chat-message--markdown` is a class on the
              // bubble itself, so `querySelector` would return null
              // here — anchor on `firstChild` instead.)
              assistantEl.insertBefore(details, assistantEl.firstChild);
            }
            const reasoningEl = assistantEl.querySelector(".chat-message__reasoning-body");
            if (reasoningEl) reasoningEl.textContent = accumulatedReasoning;
            // While only reasoning is flowing, show "Reasoning…"
            // so the user gets live feedback. The pill switches to
            // "Streaming…" the first time a content token arrives.
            if (!streamingStarted) {
              streamingStarted = true;
              setStreamState({ text: "Reasoning…", cls: "connecting" });
              const loaderEl = assistantEl.querySelector(".chat-loader");
              if (loaderEl) loaderEl.remove();
              ensureReplayButton(assistantEl);
            }
            messagesEl.scrollTop = messagesEl.scrollHeight;
          }
          if (contentDelta.length > 0) {
            // First content token: switch the pill from
            // "Reasoning…" to "Streaming…" if it was already on.
            // The reasoning block is already in place by this point
            // so we only mutate the pill text here.
            if (!streamingStarted) {
              streamingStarted = true;
              setStreamState({ text: "Streaming…", cls: "connecting" });
              // Strip the inline loader before writing real text so
              // the bubble transitions cleanly into the reply.
              //
              // The `innerHTML = ""` would normally also wipe the
              // replay button attached by `appendBubble`, but we
              // re-attach it below via `ensureReplayButton`.
              const loaderEl = assistantEl.querySelector(".chat-loader");
              if (loaderEl) loaderEl.remove();
              ensureReplayButton(assistantEl);
            } else if (reasoningDelta.length === 0) {
              // Reasoning arrived earlier; first content token now.
              setStreamState({ text: "Streaming…", cls: "connecting" });
            }
            accumulated += contentDelta;
            // Re-render the accumulated text as sanitized markdown.
            // We coalesce updates via requestAnimationFrame so a
            // burst of small tokens only triggers one parse per
            // animation frame, keeping the streaming path cheap.
            scheduleMarkdownRender(assistantEl, () => accumulated);
            messagesEl.scrollTop = messagesEl.scrollHeight;
            // Feed the raw `contentDelta` (NOT the markdown-rendered
            // HTML) to TTS so it doesn't read out `**bold**`, code
            // fences, etc. Reasoning is intentionally NOT fed —
            // TTS would otherwise speak the model's internal
            // monologue out loud.
            if (tts) tts.feed(sanitizeForTts(contentDelta));
          }
        } catch (_e) { /* skip malformed line */ }
      }
    }
    finalSource = accumulated;
    // Reasoning-without-content fallback: the model produced only
    // chain-of-thought and never emitted a `content` reply (typical
    // for a reasoning model truncated by a length cap). Without
    // this the user would see an empty bubble above the collapsible
    // reasoning block, which looks broken. Drop a short note so the
    // bubble is never silently empty.
    if (finalSource.length === 0 && accumulatedReasoning.length > 0) {
      finalSource = "[reasoning only — no answer received]";
      const note = document.createElement("p");
      note.className = "chat-message__reasoning-only-note";
      note.textContent = finalSource;
      // Insert before the reasoning `<details>` so the note reads
      // as the assistant's "answer" placeholder and the reasoning
      // stays below as supporting material.
      const reasoningEl = assistantEl.querySelector(".chat-message__reasoning");
      assistantEl.insertBefore(note, reasoningEl);
    }
    // Flush the TTS sentence buffer so the trailing partial sentence
    // (no terminator) is also synthesised and played. No-op when TTS
    // is disabled.
    if (tts) tts.flush();
  } catch (e) {
    if (e?.name === "AbortError") {
      // Render whatever we got as markdown so the user sees the
      // partial reply formatted the same way as a full one. If we
      // never received any tokens, fall back to a plain "(stopped)"
      // marker so the bubble isn't empty.
      if (accumulated) {
        applyMarkdown(assistantEl, accumulated);
        finalSource = accumulated;
      } else {
        assistantEl.textContent = "(stopped)";
        finalSource = "(stopped)";
      }
      // Stop mid-reply TTS playback on user-initiated abort (the
      // Stop button). We do NOT stop on stopOnSend because that
      // case is handled at the top of streamReply.
      if (tts) tts.stopAll();
    } else {
      // Surface the upstream's model-not-found envelope as a
      // picker so the user can swap to a model their Ollama
      // actually serves with one click. Anything else stays a
      // plain `[error] ...` marker — error paths stay
      // developer-facing diagnostics unless we can recover.
      const handled = await renderModelNotFoundIfApplicable(assistantEl, e);
      if (!handled) {
        const errText = `[error] ${e?.message || e}`;
        assistantEl.textContent = errText;
        finalSource = errText;
        appendError(e?.message || String(e));
      }
      // On a hard error the audio would keep talking about a stale
      // half-answer. Stop it.
      if (tts) tts.stopAll();
    }
  } finally {
    // Always clear the `chat-message--tool-pending` class and its
    // placeholder at stream end so the assistant's prose is visible.
    // The class was added by `appendToolBubble` to hide the prose
    // while a tool runs (so the placeholder + <details> trace
    // dominated); without this clearing, the prose stays hidden
    // forever — the LLM might stream a perfect answer (audible via
    // TTS) but the user never sees it. The <details> wrapper is
    // now the visible tool indicator; we don't need to also hide
    // the prose.
    if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
      setAssistantToolPending(assistantEl, false);
    }
    // Drop the streaming class so the per-bubble replay button
    // (hidden via CSS while the class is present) becomes visible
    // now that the reply is fully rendered. The user only sees the
    // 🔊 icon once the assistant turn is complete, never mid-stream.
    if (assistantEl) {
      assistantEl.classList.remove("chat-message--streaming");
      // Collapse the per-bubble tools footer so the default state
      // matches the "retracted after the reply settles" rule. The
      // footer is collapsed as one element (NOT per-entry) because
      // the footer itself is the user-facing affordance; per-entry
      // collapse would let a stale open entry bleed through after
      // the reply settles.
      const footer = assistantEl.querySelector(".chat-message__tools-summary");
      if (footer) footer.open = false;
      // A3: now that the reply is finalised, attach the
      // regenerate button to this last assistant bubble (and
      // remove the one we had on the previous last, if any).
      refreshRegenerateButtonVisibility();
    }
    // If a `get_weather` tool result came back successfully during
    // this reply, run the assistant finalizer (collapse long prose
    // down to a one-liner under the card; keep short
    // acknowledgments visible). Done here, not in
    // resolveToolBubble, so we never judge the assistant's prose while
    // the LLM is still streaming tokens after the tool result.
    if (inflight?.weatherFinalizeEl && assistantEl) {
      try {
        finalizeAssistantForToolResult(
          inflight.weatherFinalizeEl,
          assistantEl,
        );
      } catch (e) {
        console.warn("weather finalizer failed:", e);
      }
    }
    // Persist the raw markdown source (or the error/stopped marker)
    // rather than the rendered HTML, so the history stays small,
    // portable, and re-renderable on clients that load the page
    // later. The live bubble keeps its sanitized innerHTML. We use
    // `inflight.sessionId` (captured at request start) rather than
    // `activeSessionId()` so the abort branch still writes to the
    // correct session after a switch.
    const targetSessionId = inflight?.sessionId || sessionId;
    const h = loadHistory(targetSessionId);
    // Client-mint the id so the A3 regenerate / copy button
    // can find this row before the server round-trip resolves.
    // The post-promise reconciliation updates the bubble to
    // the canonical server id when the two differ.
    const assistantMessageId = (typeof crypto !== "undefined"
        && crypto.randomUUID)
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
    h.push({
      id: assistantMessageId,
      role: "assistant",
      content: finalSource,
      ts: Date.now(),
      model,
      version: 1,
      // Persist the reasoning trace so a reload re-renders the
      // collapsible thinking pill. Omit the key when empty to keep
      // the on-disk shape unchanged for non-reasoning models.
      reasoning: accumulatedReasoning ? accumulatedReasoning : undefined,
    });
    saveHistory(targetSessionId, h);
    if (assistantEl) {
      assistantEl.dataset.messageId = assistantMessageId;
      assistantEl.dataset.version = "1";
      assistantEl._rawText = finalSource;
    }
    touchSession(targetSessionId);
    renderSessionList();
    refreshExportMenuVisibility();
    appendMessageToServer(targetSessionId, {
      id: assistantMessageId,
      role: "assistant",
      content: finalSource,
      model,
      reasoning: accumulatedReasoning ? accumulatedReasoning : undefined,
    }).then((assignedId) => {
      if (assignedId && assignedId !== assistantMessageId) {
        if (assistantEl) assistantEl.dataset.messageId = assignedId;
        const h2 = loadHistory(targetSessionId);
        const idx = h2.findIndex((m) => m.id === assistantMessageId);
        if (idx !== -1) {
          h2[idx].id = assignedId;
          saveHistory(targetSessionId, h2);
        }
      }
    }).catch((e) => {
      console.warn("chat.js: appendMessageToServer (assistant) failed", e);
    });
    inflight = null;
    // Clear the streaming status so the pill falls back to the audio
    // state (typically "idle") before we drop the input-disable.
    setStreamState(null);
    setStreamingUi(false);
  }
}

// ---- User turn entry points ------------------------------------------------

const CHAT_URL_RE = /\bhttps?:\/\/[^\s<>"'`\])}]+/i;

function detectFirstUrl(text) {
  const m = CHAT_URL_RE.exec(String(text || ""));
  if (!m) return null;
  return m[0].replace(/[.,;:!?]+$/, "");
}

function safeHostOf(url) {
  try {
    return new URL(url).host || url;
  } catch (_e) {
    return url;
  }
}

function renderLinkPreviewCard(bubbleEl, preview) {
  if (!preview || bubbleEl.querySelector(":scope > .link-preview-card")) return;
  const url = preview.final_url || preview.url;
  if (!url) return;
  const card = document.createElement("a");
  card.className = "link-preview-card";
  card.href = url;
  card.target = "_blank";
  card.rel = "noopener noreferrer";
  const site = document.createElement("span");
  site.className = "link-preview-site";
  site.textContent = preview.site_name || safeHostOf(url);
  const title = document.createElement("span");
  title.className = "link-preview-title";
  title.textContent = preview.title || url;
  card.append(site, title);
  if (preview.description) {
    const desc = document.createElement("span");
    desc.className = "link-preview-desc";
    desc.textContent = preview.description;
    card.appendChild(desc);
  }
  bubbleEl.appendChild(card);
}

async function maybeFetchLinkPreview(sessionId, bubbleEl, messageId, text) {
  const agentNames = window.__nagentFeatures?.agent_names;
  if (!Array.isArray(agentNames) || !agentNames.includes("link_preview")) return;
  const url = detectFirstUrl(text);
  if (!url) return;
  let preview = null;
  try {
    const resp = await fetch("/v1/agents/link_preview/invoke", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...window.nagentAuth?.csrfHeaders(),
      },
      body: JSON.stringify({ arguments: { url } }),
    });
    if (!resp.ok) return;
    const body = await resp.json();
    if (body && typeof body.result === "string") {
      try {
        preview = JSON.parse(body.result);
      } catch (_e) {
        return;
      }
    }
  } catch (_e) {
    return;
  }
  if (!preview || typeof preview !== "object") return;
  if (!preview.title && !preview.description && !preview.site_name) return;
  bubbleEl._linkPreview = preview;
  renderLinkPreviewCard(bubbleEl, preview);
  const history = loadHistory(sessionId);
  const idx = history.findIndex((m) => m.id === messageId);
  if (idx !== -1) {
    history[idx].linkPreview = preview;
    saveHistory(sessionId, history);
  }
}

async function submitUserTurn(sessionId, text) {
  const trimmed = (text || "").trim();
  if (!trimmed) return;
  // Plan 1791834996882: the user just made a decision (or
  // asked a new question) — drop the paused UI so the input
  // becomes interactive again. `setStreamingUi(true)` below
  // disables the input while the new round streams, and
  // `setStreamingUi(false)` (run on round end) re-enables it.
  clearRoundPaused();
  // Pull any staged documents the user queued via the
  // composer's paperclip / drag-drop. The composer is the only
  // owner of the pending slots, so a missing module (e.g. the
  // documents feature is off, so the script tag was never
  // loaded) is a no-op rather than a crash.
  const { hint, summaries } = window.__nagentAttachments?.consumeOnSend()
    ?? { hint: "", summaries: [] };
  const userBubble = appendBubble("user", trimmed, { sessionId, attachments: summaries });
  if (userBubble) {
    maybeFetchLinkPreview(sessionId, userBubble, userBubble.dataset.messageId, trimmed);
  }
  await streamReply(sessionId, trimmed, { attachmentsHint: hint });
}

function sendTyped(textOverride) {
  const text = textOverride != null ? textOverride : inputEl.value;
  if (textOverride == null) inputEl.value = "";
  // Capture the session id at send time so the queued turn still
  // belongs to the session the user addressed. If the user switches
  // sessions before the queue drains, `resetTurnQueue()` in the
  // switch handler drops this turn — that's intentional, the user
  // explicitly moved away.
  const sessionId = activeSessionId();
  enqueueTurn(() => submitUserTurn(sessionId, text));
}

function receiveTranscript(text) {
  // No empty-text guard here: AudioCapture already filters empty
  // FinalTranscripts at the wire-protocol level.
  const sessionId = activeSessionId();
  enqueueTurn(() => submitUserTurn(sessionId, text));
}

function stop() {
  if (inflight) inflight.controller.abort();
}

async function clearChat() {
  // "Clear" deletes the *active* session entirely: the message list,
  // the sidebar entry, and the active-id pointer all go away. This
  // matches the user's mental model — "clear" means the conversation
  // is gone, not that an empty shell is left in the sidebar with a
  // "New chat" placeholder. The per-session × button still exists for
  // users who want to remove a non-active session.
  //
  // We tear down any in-flight reply first so a streaming LLM doesn't
  // race the DOM clear (the abort path writes its marker into the
  // session that was active at request start, but `deleteSession`
  // below removes that session entirely — so the marker is persisted
  // briefly into a session that's about to be wiped, which is the
  // right behaviour: nothing survives).
  if (!(await window.nagentConfirm("Clear the conversation?"))) return;
  const sid = activeSessionId();
  if (inflight) inflight.controller.abort();
  resetTurnQueue();
  // Wipe the session from the store. This removes the message key,
  // drops the descriptor, and clears the active-id pointer (handled
  // by `deleteSession`).
  deleteSession(sid);
  // Pick a replacement active session. If nothing is left we create a
  // fresh empty one so the chat input always has somewhere to land.
  const remaining = sortedSessions(loadSessions());
  if (remaining.length > 0) {
    switchToSession(remaining[0].id);
  } else {
    newSession();
  }
}

// ---- Wire up the form -------------------------------------------------------
//
// `formEl`, `stopBtn`, etc. are `lazyEl` Proxies — every access
// (read OR write) re-queries the DOM. Pre-mount accesses no-op
// (write to null returns true; read returns undefined), so the
// crash that surfaced with the inline `<script>` block change
// (which moved `index.html` re-emission into the `app-shell-mount`
// path) is gone. auth.js dispatches `app-shell-mounted` after
// cloning the template into `#app-root`; every access after
// that event sees the live element and the wire-up happens
// automatically.

let _formWired = false;
function wireFormOnce() {
  if (_formWired) return;
  const form = document.getElementById("chat-form");
  if (!form) return;
  _formWired = true;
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
      // path stays the browser's default (no manual `value += "\n"` dance).
      // The `isComposing` guard avoids hijacking Enter while an IME is
      // open — pressing Enter to confirm a CJK candidate must not send
      // the half-typed composition as a message.
      if (e.key === "Enter"
          && !e.shiftKey && !e.ctrlKey && !e.metaKey
          && !e.isComposing) {
        e.preventDefault();
        sendTyped();
      } else if (e.key === "Escape" && inflight) {
        e.preventDefault();
        stop();
      }
    });
  }
  // A1: wire the per-session export menu. The handler reads the
  // current session's title + history, runs the matching
  // formatter, and triggers a download via the same
  // `URL.createObjectURL` + programmatic `<a download>` click
  // pattern the Transcript-mode exporter uses. The `[disabled]`
  // attribute is lifted by `refreshExportMenuVisibility` on
  // every `appendBubble` / `renderHistory`.
  const exportMenu = document.getElementById("chat-export-menu");
  if (exportMenu) {
    exportMenu.addEventListener("click", (e) => {
      // The menu items are `<button data-format>` (role=menuitem), not
      // anchors — match both so the click actually reaches the exporter.
      const target = e.target.closest("[data-format]");
      if (!target) return;
      e.preventDefault();
      runSessionExport(target.dataset.format);
    });
  }
  refreshExportMenuVisibility();
}

/**
 * Lift / drop the `[disabled]` flag on the export menu based
 * on whether the active session has at least one message.
 * Mirrors the same `disabled` contract the Transcript-mode
 * `#download-menu` uses (so the dropdown greys out until a
 * turn has actually landed).
 */
function refreshExportMenuVisibility() {
  const menu = document.getElementById("chat-export-menu");
  if (!menu) return;
  const sid = activeSessionId();
  if (!sid) {
    menu.setAttribute("disabled", "");
    return;
  }
  const history = loadHistory(sid);
  if (history.length === 0) {
    menu.setAttribute("disabled", "");
  } else {
    menu.removeAttribute("disabled");
  }
}

function runSessionExport(format) {
  const sid = activeSessionId();
  if (!sid) return;
  const sessions = loadSessions();
  const session = sessions.find((s) => s.id === sid);
  const history = loadHistory(sid);
  const payload = {
    id: sid,
    title: session?.title || "",
    messages: history,
  };
  let content, mime, ext;
  try {
    if (format === "md") {
      content = exportFormatMarkdown(payload);
      mime = "text/markdown";
      ext = "md";
    } else if (format === "json") {
      content = exportFormatJson(payload);
      mime = "application/json";
      ext = "json";
    } else if (format === "html") {
      content = exportFormatHtml(payload);
      mime = "text/html";
      ext = "html";
    } else {
      console.warn("chat.js: unknown export format", format);
      return;
    }
  } catch (e) {
    console.warn("chat.js: export formatter threw", e);
    return;
  }
  exportDownloadBlob(content, mime, exportFilenameFor(payload.title, ext));
}
window.addEventListener("app-shell-mounted", wireFormOnce);
// In the unlikely event the shell is already mounted (a cached
// page reload with `appRoot.firstChild` already populated),
// wire up immediately.
wireFormOnce();

// Post-mount rehydrate: every render that touched DOM elements
// pre-mount was a no-op (the `lazyEl` Proxy swallows null-element
// writes). After the shell mounts, re-run the relevant renderers
// so the UI actually reflects the persisted state.
//
// `currentSessionId` was set during the pre-mount boot via
// `activeSessionId()` (which falls back to the most-recent
// session in localStorage or mints a fresh one). Re-rendering
// here means the user immediately sees the session sidebar +
// chat history on first load, without waiting for a tab click.
// Server-side feature flags. The endpoint is fetched once per
// page load (after `/api/me` succeeds) and the result lives on
// `window.__nagentFeatures`. UI modules read `feature(name)`
// before rendering — every feature defaults to `false` so a
// missing endpoint / a 401 / a network failure hides the
// corresponding UI rather than failing open. The cache is
// rebuilt on every page load (no `localStorage`) so an operator
// who flips a config flag and rebuilds the server sees the new
// state on the next refresh.
const DEFAULT_FEATURES = Object.freeze({
  documents: false,
  llm: false,
  // `chat` is the `[chat].enabled` / `CHAT_ENABLED` master switch
  // (default true server-side). The chat UI is available only when
  // this is true AND at least one LLM provider serves models — see
  // `chatAvailable()`.
  chat: false,
  // `llm_models` is the list the server returned in its
  // `/api/features` response — populated only when `llm: true`.
  // Default is `[]` so a missing / failed feature fetch leaves the
  // dropdown empty (the loadModels fallback then renders the
  // "(no models)" placeholder).
  llm_models: Object.freeze([]),
  // `llm_provider` is the `[llm].provider` string from
  // `/api/features` ("ollama" | "openai-compatible" | "mistral");
  // `null` when the LLM proxy is off or the fetch failed. Used to
  // pick the right remediation hint on a `model_not_found` error.
  llm_provider: null,
  // `stt` gates the entire speech-to-text surface — both modes
  // (Transcript Record button + Discussion mic button + their
  // language pickers + voice oscilloscope). `false` when the
  // server was started with `[stt].enabled = false` or
  // `STT_ENABLED=false`; defaults to `true` so the
  // historical "STT is always wired" behaviour holds.
  stt: true,
  tts: false,
  agents: false,
  agent_names: Object.freeze([]),
  chat_sessions: false,
  tools: Object.freeze([]),
});
let nagentFeatures = { ...DEFAULT_FEATURES };
const featureListeners = new Set();
function feature(name) {
  return Boolean(nagentFeatures[name]);
}
// True when at least one provider group carries models (the flat
// `llm_models` fallback covers servers that only send that field).
function hasLlmProviders() {
  const groups = nagentFeatures.llm_model_groups;
  if (Array.isArray(groups) && groups.some((g) => Array.isArray(g.models) && g.models.length > 0)) {
    return true;
  }
  return Array.isArray(nagentFeatures.llm_models) && nagentFeatures.llm_models.length > 0;
}
// The chat UI is usable only when the server allows chat AND at
// least one LLM provider is available — otherwise it stays greyed
// out (disabled notice / hidden Discussion tab).
function chatAvailable() {
  return feature("chat") && hasLlmProviders();
}
function subscribeFeatures(listener) {
  featureListeners.add(listener);
  return () => featureListeners.delete(listener);
}
function emitFeatures() {
  for (const l of featureListeners) {
    try { l(nagentFeatures); } catch (e) { console.warn("feature listener threw", e); }
  }
}
async function refreshFeatures() {
  try {
    const resp = await fetch("/api/features", {
      credentials: "same-origin",
      cache: "no-store",
      headers: { Accept: "application/json" },
    });
    if (!resp.ok) {
      // 401 (anonymous), 404 (auth disabled), or 5xx — keep
      // defaults (every UI section hidden). The user sees a
      // minimal but functional shell.
      nagentFeatures = { ...DEFAULT_FEATURES };
      emitFeatures();
      return;
    }
    const body = await resp.json();
    // Merge defensively: server may be ahead of client (new
    // field added) — fall back to the default for missing keys.
    nagentFeatures = { ...DEFAULT_FEATURES, ...body };
    emitFeatures();
  } catch (e) {
    // Network failure: keep defaults. The UI is degraded
    // (panels hidden) but the page still loads.
    console.warn("features: /api/features fetch failed", e);
    nagentFeatures = { ...DEFAULT_FEATURES };
    emitFeatures();
  }
}
// Back-compat alias for `readNagentConfig()` — the documents
// module used to read `#nagent-config` from the HTML; that
// block is gone now and the panel reads `feature("documents")`.
export function readNagentConfig() {
  return { documentsEnabled: feature("documents") };
}

// Expose the feature registry on `window.__nagentFeatures` so
// the `documents.js` module (which lives in a separate file
// and avoids the chat.js ↔ documents.js cyclic import) can read
// it without going through `import`. Every reader also subscribes
// via `subscribeFeatures` so a future feature toggle (e.g.
// after a settings panel mutation) propagates without a page
// reload.
//
// `__nagentFeatures` is a getter (not a one-time assignment)
// because `nagentFeatures` is REASSIGNED in `refreshFeatures` —
// a plain `window.__nagentFeatures = nagentFeatures` would freeze
// the property on the original DEFAULT_FEATURES object, leaving
// every consumer (the Documents panel, the new composer attach
// module) reading `documents: false` even after a successful
// `/api/features` response. The getter returns the live binding
// on every read. `__nagentFeature` is already a function
// (closure over the same `nagentFeatures` binding) and is the
// preferred reader — see `composer-attachments.js#feature()`.
Object.defineProperty(window, "__nagentFeatures", {
  get: () => nagentFeatures,
  configurable: true,
});
window.__nagentFeature = feature;
window.__nagentSubscribeFeatures = subscribeFeatures;

function rehydrateAfterMount() {
  // Make sure `currentSessionId` is bound before we render —
  // `activeSessionId()` is idempotent (no-op when the persisted
  // id is current).
  const sid = activeSessionId();
  renderSessionList();
  renderHistory(sid);
  // The inline approval cards for any `needs_approval` tool entries
  // that survived a page reload are already rendered by
  // `renderHistory` → `resolveToolBubble` → `appendApprovalCard`.
  // The old `<dialog>` modal fallback (`openApprovalModal`) is no
  // longer the primary surface; the inline card lives in the main
  // chat scroll and stays visible regardless of the tool trace's
  // collapsed state. The matching paused-state (chat-root
  // `data-paused` + user-bubble pill) is already re-applied by
  // `renderHistory` → `rehydratePausedState`.
  // Documents panel: `initDocumentsPanel` already wired the
  // listeners; refresh now that the shell is mounted.
  Documents.setSessionId(sid);
  // Subscribe to feature-flag updates BEFORE the fetch fires so we
  // do not race against the response: the first `emitFeatures()`
  // inside `refreshFeatures` already calls our subscriber, which
  // calls `loadModels()` synchronously and paints the dropdown as
  // soon as `/api/features` resolves. The model list now lives on
  // `feature("llm_models")` (server fetches the upstream `/v1/models`
  // when the request comes in and bakes the list into the response),
  // so the chat UI does not need a separate `/v1/models` round-trip.
  subscribeFeatures(loadModels);
  // Refresh feature flags once the shell is mounted so the
  // UI can hide disabled sections. The fetch is async; the
  // renderers that gated themselves on `feature(name)` will
  // re-render via the subscriber callback.
  refreshFeatures();
  // Hide UI controls that are not applicable to the current
  // server build. We subscribe to feature changes so a future
  // toggle re-evaluates without a page reload.
  applyFeatureGates();
}

function applyFeatureGates() {
  // Hide the Discussion-mode tab when the LLM proxy is not
  // wired. The mode toggle then collapses to a single Transcript
  // button; the `modechange` listener (registered below) never
  // sees a `discussion` switch in that case, so the rest of
  // the chat code doesn't need a parallel check.
  const discussionBtn = document.getElementById("mode-discussion-btn");
  if (discussionBtn) {
    discussionBtn.hidden = !chatAvailable();
  }
  // Document-attach surface (paperclip + chip tray). The
  // composer module owns its own empty-tray visibility — it
  // re-runs `applyGate()` on every feature emit, and the
  // hidden-when-empty invariant is local to the tray state.
  const attachBtn = document.getElementById("chat-attach-btn");
  const attachTray = document.getElementById("chat-attach-chips");
  if (attachBtn) attachBtn.toggleAttribute("hidden", !feature("documents"));
  if (attachTray) attachTray.toggleAttribute("hidden", !feature("documents"));

  // STT surface (mic button + language picker + voice
  // oscilloscope, in both Transcript and Discussion modes).
  // When the server reports `stt: false` we hide every STT
  // control up-front; the `AudioCapture` constructor never
  // runs in that case because the modes that would call it
  // are unreachable from the UI.
  const sttOff = !feature("stt");
  for (const id of [
    "record-btn",                     // Transcript Record
    "lang-select",                    // Transcript language picker
    "translate-check",                // Transcript translate-to-EN
    "inactivity-check",               // Transcript auto-stop
    "voice-graph-transcript",         // Transcript oscilloscope
    "chat-record-btn",                // Discussion mic
    "chat-lang-select",               // Discussion language picker
    "chat-translate-check",           // Discussion translate-to-EN
    "chat-backend-info",              // Discussion backend chip
    "voice-graph-discussion",         // Discussion inline oscilloscope
  ]) {
    const el = document.getElementById(id);
    if (el) el.toggleAttribute("hidden", sttOff);
  }
  // The Discussion-mode STT controls sit inside `<section
  // class="chat-audio">`; hide the whole block so its label
  // and layout chrome disappear too. The Transcript-mode
  // controls live inside `<section class="controls">` — we
  // hide the same way so the Record button + language
  // picker + checkboxes disappear in one DOM flip.
  for (const sel of [".chat-audio", "#view-transcript > .controls"]) {
    const el = document.querySelector(sel);
    if (el) el.toggleAttribute("hidden", sttOff);
  }
  // Body-level class lets the CSS fold any leftover STT
  // surface (e.g. transcript shortcuts) without each consumer
  // having to subscribe to the feature stream.
  document.body.classList.toggle("stt-disabled", sttOff);

  // TTS surface (master "Read aloud" toggle + the per-bubble
  // replay button 🔊). The per-bubble visibility is
  // refreshed through `refreshReplayButtonVisibility()` which
  // already consults `feature("tts")`; here we hide the
  // static DOM nodes (label, settings drawer, test button)
  // that ship hidden in the HTML and are unhidden by
  // `probeTtsVoices` on a 200 from `/v1/audio/voices`.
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

  // Gate the export menu + per-bubble edit pencil on the
  // `chat_messages` table (the body-level class is the CSS
  // gate; the migration shim fires from here when the flag
  // flips on).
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

// One-shot: tracks whether the localStorage→server migration
// shim has fired for this page load. Reset on a hard reload
// (the module is re-evaluated) so a transient failure on the
// first attempt can retry on the second.
let migratedToServer = false;

// Subscribe ONCE at module load so every `emitFeatures` triggers
// exactly one re-apply. Subscribing inside `applyFeatureGates`
// (the earlier iteration) caused an exponential listener
// explosion: each emit fired the listener, which subscribed a
// new listener, which fired on the next emit, doubling the
// count — the page froze within seconds of `/api/features`
// returning. The one-shot `subscribeFeatures` call below
// matches the pattern used by `documents.js` and keeps the
// listener set bounded at one entry per consumer.
subscribeFeatures(applyFeatureGates);
window.addEventListener("app-shell-mounted", rehydrateAfterMount);
// Eager rehydrate when the shell is already mounted (a cached
// page reload).
rehydrateAfterMount();

// Global voice shortcut: Ctrl+Shift+D (or Cmd+Shift+D on macOS)
// toggles the voice recording session, regardless of which element
// currently has focus. Bound at the document level so the user can
// trigger it from the textarea, the sidebar, or anywhere else in
// the Discussion view without first clicking the mic button.
//
// We gate on `globalThis.__nagentMode?.current() === "discussion"`
// so the shortcut is a no-op while the Transcript view is active —
// no point starting a voice capture that would land in the wrong
// mode's transcript. `preventDefault` stops Chromium from
// interpreting Ctrl+D as "bookmark this page", which would steal
// focus and pop a dialog on some browsers.
//
// We also gate on `feature("stt")`: when the server was started
// with `STT_ENABLED=false` the `/ws` route is not registered, so
// the AudioCapture instance would fail every connect attempt. The
// Transcript-mode equivalent (`Ctrl+Shift+R` in `shortcuts.js`)
// is gated the same way there.
document.addEventListener("keydown", (e) => {
  if (globalThis.__nagentMode?.current() !== "discussion") return;
  if (!feature("stt")) return;
  if (e.key !== "D" && e.key !== "d") return;
  if (!e.shiftKey) return;
  if (!e.ctrlKey && !e.metaKey) return;
  if (e.altKey) return;
  e.preventDefault();
  // `audioCapture` is created on `app-shell-mounted`; null pre-mount.
  audioCapture?.toggle();
});

// ---- Audio capture (Discussion mode) ---------------------------------------
//
// `AudioCapture` accesses DOM elements (`buttonEl`,
// `canvasEl`, …) in its constructor. Those elements live inside
// `<template id="app-shell-template">` so they're null at module
// load time — instantiating `AudioCapture` at the top of chat.js
// would crash on `cfg.buttonEl.addEventListener(...)`. Defer the
// construction to `app-shell-mounted` (dispatched by `auth.js`
// after the template is cloned into `#app-root`) so every
// element handle resolves.
//
// `audioCapture` is a `let` (not `const`) and starts as `null`;
// the keyboard shortcut below no-ops when it's null. After mount,
// the global Ctrl/Cmd+Shift+D listener delegates to
// `audioCapture.toggle()` which now exists.
let audioCapture = null;
function initAudioCaptureOnce() {
  if (audioCapture) return;
  const buttonEl = document.getElementById("chat-record-btn");
  if (!buttonEl) return; // shell not mounted yet
  audioCapture = new AudioCapture({
    buttonEl,
    statusEl: null, // merged into #chat-status via the onStatusChange callback
    // Discussion-mode instance of the shared voice oscilloscope widget.
    // The DOM element lives inline as a voice bubble inside
    // #chat-messages (see §4.10 of docs/ui_features.md), distinct from
    // the Transcript-mode instance mounted at the top of the transcript
    // view. Each `AudioCapture` owns its own canvas/level; the only
    // shared resource is the underlying MicVAD singleton.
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
      setAudioStatus(text, cls);
    },
  });
}
window.addEventListener("app-shell-mounted", initAudioCaptureOnce);
// Best-effort eager init: if the shell was already mounted (a
// cached page reload), wire it up without waiting for the event.
initAudioCaptureOnce();

// ---- Text-to-Speech (Piper, local) -----------------------------------------
//
// Settings are persisted to `localStorage` (with try/catch wrapping to
// tolerate private-mode browsers) so the user's voice + speed choice
// survives a page reload. Defaults are conservative: TTS off, neutral
// speed, "stop on new message" on (matches typical chat UX where each
// user turn is a fresh interaction).

// localStorage helpers — try/catch wrapping because Safari private
// mode throws on `setItem`. We never throw from these helpers; failed
// writes silently fall back to in-memory state for the session.
function lsGet(key) {
  try { return localStorage.getItem(key); } catch (_) { return null; }
}
function lsSet(key, value) {
  try { localStorage.setItem(key, value); } catch (_) { /* ignored */ }
}
function lsGetBool(key, fallback) {
  const v = lsGet(key);
  if (v === null) return fallback;
  return v === "1" || v === "true";
}
function lsGetNum(key, fallback) {
  const v = lsGet(key);
  if (v === null || v === "") return fallback;
  const n = parseFloat(v);
  return Number.isFinite(n) ? n : fallback;
}

/**
 * Strip markdown syntax from `text` so espeak-ng doesn't phonemise
 * characters that are meaningful in markdown but meaningless to a
 * TTS engine:
 *
 *   `*`, `**`, `_`, `__`, `` ` ``, `#`, `>`, `[]()`, `![]()`, etc.
 *
 * espeak-ng's tokenizer falls back to spelling out isolated
 * punctuation marks when it can't classify them as a known symbol,
 * so `**bold**` becomes "astérisque astérisque bold astérisque
 * astérisque" -- annoying and breaks the prose rhythm.
 *
 * The sanitisation is regex-based (not a full markdown parser) and
 * applied at DELTA granularity, so a multi-delta construct like
 * `**bo` + `ld**` may briefly match an extra `*` mid-stream. In
 * practice LLM tokens are short enough that this rarely happens,
 * and a stray single `*` is far less audible than the double form.
 *
 * The visible bubble still renders the original markdown via
 * `marked.parse` + `DOMPurify` -- only the TTS path gets the
 * plain-text variant.
 */
function sanitizeForTts(text) {
  if (!text) return "";
  return text
    // Fenced code blocks: drop entirely. Piper would otherwise try
    // to read identifiers and punctuation from code, which sounds
    // awful. The markdown renderer keeps the original block for
    // visual users.
    .replace(/```[\s\S]*?```/g, " ")
    // Inline code: keep content, drop backticks.
    .replace(/`+([^`]+?)`+/g, "$1")
    // Images: keep alt text, drop `![]()` boilerplate.
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    // Links: keep visible text, drop URL.
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    // Reference-style short links (`[text][ref]`).
    .replace(/\[([^\]]+)\]\[[^\]]*\]/g, "$1")
    // Reference-style link definitions (`[1]: https://...`).
    .replace(/^\s{0,3}\[[^\]]+\]:\s+\S+.*$/gm, "")
    // Bold then italic (longer match first so `**` wins over `*`).
    .replace(/\*\*([^*\n]+?)\*\*/g, "$1")
    .replace(/__([^_\n]+?)__/g, "$1")
    .replace(/(^|[^*])\*([^*\n]+?)\*(?!\*)/g, "$1$2")
    .replace(/(^|\s)_([^_\n]+?)_(?!\w)/g, "$1$2")
    // Strikethrough.
    .replace(/~~([^~\n]+?)~~/g, "$1")
    // Orphan asterisks (NOT between digits): `A single * is here.`
    // and stray bullet markers mid-line. We explicitly keep `*`
    // between digits so arithmetic like `2*3=6` reads as
    // "deux multiplié trois égalent six" rather than collapsing to
    // "23=6". Piper's espeak-ng reads a bare `*` as "astérisque",
    // which is the whole point of this rule.
    .replace(/([^\d\s]|^)\*(?=[^\d\s]|$)/g, "$1")
    .replace(/(?<=[^\d\s]|^)\*(?=[^\d\s\s]|$)/g, "")
    // Heading markers at line start.
    .replace(/^\s{0,3}#{1,6}\s+/gm, "")
    // Blockquote markers at line start (only when at start; leave
    // comparison `>` mid-sentence alone so espeak-ng can read
    // "x supérieur 5" rather than collapsing to "x5").
    .replace(/^\s{0,3}>\s?/gm, "")
    // Unordered list markers at line start (`-`, `*`, `+`). The
    // hyphen case is tricky: a real em-dash `—` is wider, so this
    // matches ASCII `-` only and leaves prose hyphens alone.
    .replace(/^\s{0,3}[-*+]\s+/gm, "")
    // Ordered list markers (`1.`, `2.`, ...) at line start.
    .replace(/^\s{0,3}\d+\.\s+/gm, "")
    // Horizontal rules (3+ dashes/asterisks/underscores alone).
    .replace(/^\s{0,3}[-*_]{3,}\s*$/gm, "")
    // HTML-ish tags.
    .replace(/<\/?[a-zA-Z][^>]*>/g, "")
    // Stray HTML entities (`&`, `<`, `>`, `&#NNN;`).
    // Keep named entities that may carry semantics the user typed
    // literally (e.g. `&` in prose) but strip the common ones
    // espeak-ng would otherwise read as "et commercial", "inférieur
    // strict", etc.
    .replace(/&(?:amp|lt|gt|quot|apos|nbsp);/g, " ")
    // Trailing whitespace per line (keeps sentence boundaries clean).
    .replace(/[ \t]+$/gm, "");
}

const TTS_LS_ENABLED  = "nagent.chat.ttsEnabled";
const TTS_LS_VOICE_EN = "nagent.chat.tts.voiceEn";
const TTS_LS_VOICE_FR = "nagent.chat.tts.voiceFr";
const TTS_LS_SPEED    = "nagent.chat.tts.speed";
const TTS_LS_AUTOPLAY = "nagent.chat.tts.autoplay";
const TTS_LS_STOPSEND = "nagent.chat.tts.stopOnSend";

/**
 * Resolve the current TTS settings from the DOM controls (which are
 * the source of truth at runtime — `localStorage` only seeds them on
 * boot). Called by `streamReply` once per turn so a user changing the
 * speed mid-conversation takes effect on the very next request.
 */
function getTtsSettings() {
  return {
    enabled: !!$("chat-tts-check")?.checked,
    voiceEn: $("chat-tts-voice-en")?.value || "",
    voiceFr: $("chat-tts-voice-fr")?.value || "",
    // Speed slider: 0.5…1.5x where smaller = faster. Piper's
    // `length_scale` is inverted: >1 = slower. We send the slider
    // value directly (the server applies the mapping). 1.0x is the
    // neutral value.
    speed: parseFloat($("chat-tts-speed")?.value || "1.0") || 1.0,
    autoplay: !!$("chat-tts-autoplay")?.checked,
    stopOnSend: !!$("chat-tts-stop-on-send")?.checked,
  };
}

/**
 * Voice resolver used by `tts.js`. Reads the per-user *reply*
 * language preference (NOT the STT input language picker — the
 * two are decoupled so a user transcribing in one language but
 * asking for replies in another gets replies spoken in the right
 * voice). Returns the corresponding voice id from the saved
 * settings. Defaults to English when the hint is empty / unknown
 * — mirrors `TtsEngine::default_voice_for` server-side.
 */
function resolveTtsVoice() {
  const s = getTtsSettings();
  const lang = (getReplyLanguage() || "").toLowerCase();
  if (lang === "fr" || lang.startsWith("fr-")) return s.voiceFr;
  return s.voiceEn;
}

/**
 * Show / hide the per-bubble replay button. The button is visible
 * on every assistant bubble when the server reports TTS support
 * (`probeTtsVoices` sets `window.__ttsAvailable = true` on success).
 * The master `#chat-tts-check` is independent — clicking the button
 * toggles the master on if needed, so a first-time user can hear
 * replies without having to find the Advanced drawer first.
 *
 * When the probe hasn't completed yet (still in flight at boot),
 * `__ttsAvailable` is undefined and we default to showing the
 * button optimistically; if the probe fails, the click handler's
 * 503 / network error surfaces a toast to the user.
 *
 * The runtime `feature("tts")` flag (from `/api/features`) is the
 * authoritative source — when the server was started with
 * `[tts].enabled = false` the `/v1/audio/*` routes are not even
 * registered, so the probe is guaranteed to fail and we hide every
 * replay button up-front. The probe still acts as a redundant
 * runtime check (e.g. the operator may have rebuilt the server
 * without the `tts` cargo feature, which removes the routes
 * without flipping the runtime flag).
 */
function refreshReplayButtonVisibility() {
  const serverTtsOn = feature("tts");
  const probeOk = window.__ttsAvailable !== false;
  const available = serverTtsOn && probeOk;
  document.querySelectorAll(".chat-message-replay").forEach((btn) => {
    btn.hidden = !available;
  });
}

/**
 * Replay a single assistant message aloud. Unlike the streaming
 * autoplay (`tts.feed` per SSE delta), this sends the FULL
 * sanitised text in one HTTP round-trip, which is what the user
 * asked for: one chunk per click, no per-sentence latency.
 *
 * Click semantics:
 *   - Idle         -> speak full text
 *   - Playing this -> stop playback
 *   - Playing other-> stop the other, speak this one
 *
 * Visual state is tracked via a `playing` class on the button
 * (icon swap is in CSS) and a global `currentReplayButton`
 * pointer so we can clear the icon when the audio ends.
 */
let currentReplayButton = null;
async function replayMessage(div, btn) {
  // Implicit enable: if the master `#chat-tts-check` is off (the
  // user found this button on a bubble they didn't know was
  // gated), flip it on so the click actually does something. The
  // change handler refreshes button visibility (no-op under the new
  // always-visible behaviour) and persists the new state.
  const check = $("chat-tts-check");
  if (check && !check.checked) {
    check.checked = true;
    check.dispatchEvent(new Event("change", { bubbles: true }));
  }
  // Build the plain-text version from the bubble's textContent so
  // we don't ship innerHTML to the TTS server. We deliberately do
  // NOT strip markdown here -- the button reads the bubble after
  // sanitisation, but since DOMPurify already threw away scripts,
  // textContent is safe.
  const raw = (div.textContent || "").trim();
  if (!raw) return;
  // Strip markdown markers a second time so image alt text and
  // bullet markers rendered by `marked.parse` don't get read
  // either (e.g. a `<ul>` becomes empty lines that the TTS buffer
  // would otherwise split on).
  const text = sanitizeForTts(raw);
  if (!text.trim()) return;

  // Toggle: if this same button is already playing, stop.
  if (btn.classList.contains("chat-message-replay--playing")) {
    _ttsPlayer?.stopAll();
    return;
  }

  // Clear any other playing button's state (icon + aria + title).
  if (currentReplayButton && currentReplayButton !== btn) {
    clearReplayPlayingState(currentReplayButton);
  }
  // Cancel whatever the autoplay or another replay was doing.
  _ttsPlayer?.stopAll();
  // Now wait one microtask so the previous fetch's AbortController
  // settles, then start the new playback.
  await new Promise((r) => setTimeout(r, 0));
  _ttsPlayer = getOrCreateTtsPlayer();
  applyReplayPlayingState(btn);
  currentReplayButton = btn;
  // Use the single-shot `speak` path: one fetch, one decode, one
  // play. We do NOT chain into the autoplay feed/flush -- this is
  // an isolated, user-triggered utterance.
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

/**
 * Toggle a replay button into the "playing" visual state:
 * add the class (which swaps the icon + paints the
 * accent background via CSS) and update the aria-label +
 * title so a screen reader / tooltip reflects the
 * "click to stop" affordance. The function is split out
 * from `replayMessage` so the two `onEnd` / `catch` paths
 * can both call the same undo.
 */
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

// Wire DOM events on the TTS controls. Done once at boot; the values
// are persisted on every change so a reload restores them.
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
  // `check` may be absent if the server didn't render the controls
  // (TTS disabled, or older HTML). `settings` may be absent if the
  // HTML still uses the pre-refactor `<details>` wrapper. Either
  // being missing is fatal for TTS wiring -- bail out cleanly so the
  // rest of the discussion view still works.
  if (!check) return;
  if (!settings) return;

  // Seed from localStorage. We always read the saved value first so
  // the UI is immediately consistent with the user's last choice.
  check.checked = lsGetBool(TTS_LS_ENABLED, false);
  // Default voices mirror the server defaults so the selectors are
  // meaningful even before /v1/audio/voices responds.
  if (voiceEnEl && !voiceEnEl.value) voiceEnEl.value = lsGet(TTS_LS_VOICE_EN) || "en_US-lessac-medium";
  if (voiceFrEl && !voiceFrEl.value) voiceFrEl.value = lsGet(TTS_LS_VOICE_FR) || "fr_FR-upmc-medium";
  if (speedEl) {
    speedEl.value = String(lsGetNum(TTS_LS_SPEED, 1.0));
    if (speedDisp) speedDisp.textContent = `${parseFloat(speedEl.value).toFixed(2)}x`;
  }
  if (autoEl) autoEl.checked = lsGetBool(TTS_LS_AUTOPLAY, true);
  if (stopEl) stopEl.checked = lsGetBool(TTS_LS_STOPSEND, true);

  // Show / hide the TTS settings block (folded into the main
  // `.chat-advanced` drawer) based on the master toggle. The block
  // is hidden by default; we toggle the `[hidden]` attribute here.
  function syncAdvancedVisibility() {
    settings.hidden = !check.checked || !feature("tts");
  }
  syncAdvancedVisibility();

  check.addEventListener("change", () => {
    lsSet(TTS_LS_ENABLED, check.checked ? "1" : "0");
    syncAdvancedVisibility();
    // Reveal/hide the per-message replay button on every existing
    // assistant bubble. New bubbles are wired in `appendMessage`
    // and inherit the current state automatically.
    refreshReplayButtonVisibility();
    // First time the user enables TTS we lazy-create the
    // AudioContext so the browser autoplay policy is satisfied.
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

  // Test button: synthesise a fixed phrase and play it. Uses the
  // same `tts` instance the LLM replies go through, so this is a
  // true end-to-end check (voice, network, decoding, playback).
  testBtn?.addEventListener("click", async () => {
    ensureTtsAudioContext();
    try {
      const tts = getOrCreateTtsPlayer();
      const resp = await fetch("/v1/audio/speech", {
        method: "POST",
        headers: { "Content-Type": "application/json", ...window.nagentAuth?.csrfHeaders() },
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
      // Stop whatever else might be playing so the test phrase is
      // immediately audible.
      tts.stopAll();
      tts.schedule(audioBuf);
    } catch (e) {
      appendError(`TTS test failed: ${e?.message || e}`);
    }
  });
}

// Lazily create the AudioContext. The first call must be triggered
// by a user gesture handler (toggle / Test button) so the browser
// autoplay policy is satisfied. The returned context is reused for
// every subsequent `feed()` call in the same session.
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

// Singleton TtsPlayer. We reuse it across turns so the Web Audio
// queue and the `AudioContext` are stable; otherwise every new reply
// would incur the cost of a fresh context.
let _ttsPlayer = null;
function getOrCreateTtsPlayer() {
  if (_ttsPlayer) return _ttsPlayer;
  _ttsPlayer = NagentTts.create({
    endpoint: "/v1/audio/speech",
    voiceResolver: resolveTtsVoice,
    // `speed` is read from settings on every `feed()` call via the
    // closure here — we don't snapshot it at construction time so
    // mid-conversation slider tweaks take effect immediately.
    speed: () => getTtsSettings().speed,
  });
  return _ttsPlayer;
}

/**
 * Probe `GET /v1/audio/voices`. On 200, populate the two voice
 * selectors and reveal the `#chat-tts-label` checkbox. On 503 or any
 * error, leave the controls hidden — the server has TTS disabled
 * (or has no voices installed) so the user has nothing to enable.
 */
async function probeTtsVoices() {
  try {
    const resp = await fetch("/v1/audio/voices");
    if (!resp.ok) return; // server has no TTS or no voices — leave hidden
    // Server has TTS: surface the per-message replay button on every
    // existing and future assistant bubble.
    window.__ttsAvailable = true;
    refreshReplayButtonVisibility();
    const body = await resp.json();
    const label = $("chat-tts-label");
    if (label) label.hidden = false;
    const voiceEnEl = $("chat-tts-voice-en");
    const voiceFrEl = $("chat-tts-voice-fr");
    if (voiceEnEl) {
      voiceEnEl.innerHTML = "";
      for (const v of body.voices || []) {
        const opt = document.createElement("option");
        opt.value = v.id;
        opt.textContent = `${v.id} (${v.language || "?"}, ${v.sample_rate} Hz)`;
        voiceEnEl.appendChild(opt);
      }
      // Restore the saved voice if it still exists; otherwise fall
      // back to the server-suggested default.
      const saved = lsGet(TTS_LS_VOICE_EN);
      const hasSaved = saved && Array.from(voiceEnEl.options).some((o) => o.value === saved);
      voiceEnEl.value = hasSaved ? saved : (body.default_voice_en || voiceEnEl.value);
    }
    if (voiceFrEl) {
      voiceFrEl.innerHTML = "";
      for (const v of body.voices || []) {
        const opt = document.createElement("option");
        opt.value = v.id;
        opt.textContent = `${v.id} (${v.language || "?"}, ${v.sample_rate} Hz)`;
        voiceFrEl.appendChild(opt);
      }
      const saved = lsGet(TTS_LS_VOICE_FR);
      const hasSaved = saved && Array.from(voiceFrEl.options).some((o) => o.value === saved);
      voiceFrEl.value = hasSaved ? saved : (body.default_voice_fr || voiceFrEl.value);
    }
  } catch (_) {
    // Network error / offline — leave controls hidden.
  }
}

// Boot the TTS UI: probe the server, wire DOM, restore persisted
// settings. Runs once after the AudioCapture is constructed.
probeTtsVoices();
wireTtsControls();

// Locale-aware defaults: preselect the discussion-mode STT input
// language from the browser locale if it matches one of the
// options; otherwise keep "Auto-detect" (empty value). The
// reply-language picker gets the same treatment inside
// `wireLocationControlsOnce` so the server-side state still wins
// after the preferences fetch resolves.
preselectFromBrowser($("chat-lang-select"));

// ---- Session management ---------------------------------------------------
//
// Sidebar primitives. `renderSessionList` is the single source of UI
// truth for the sidebar — every mutation (new / delete / switch /
// rename-on-first-turn) calls back into it so the DOM and the
// `loadSessions()` snapshot can't drift apart. The active item is
// styled via `aria-current="true"` and a dedicated class so screen
// readers and CSS both pick it up.

function deleteSession(id) {
  // The store handles the storage side; we additionally clear the
  // active-id pointer so a follow-up call to `activeSessionId()` picks
  // a replacement from whatever's left.
  storeDeleteSession(id);
  if (currentSessionId === id) {
    currentSessionId = "";
    setActiveId("");
  }
}

function switchToSession(id) {
  if (!id || id === currentSessionId) return;
  // Tear down the current reply (if any) and drop anything queued for
  // the previous session. The `finally` block in `streamReply` writes
  // the abort marker to the *previous* session via `inflight.sessionId`,
  // so the user sees the partial reply in the conversation they
  // actually addressed.
  if (inflight) inflight.controller.abort();
  resetTurnQueue();
  currentSessionId = id;
  setActiveId(id);
  // Re-render the message list from the new session's history. The
  // streaming UI is already torn down by the abort path; we just need
  // to swap the bubbles.
  renderHistory(id);
  renderSessionList();
  // Refresh the documents panel so the list matches the now-active
  // session. `setSessionId` updates the header the upload / list /
  // delete endpoints use; `refresh()` re-fetches the rows.
  Documents.setSessionId(id);
  inputEl.focus();
}

function newSession() {
  const session = createSessionObj();
  persistNewSession(session);
  // Same teardown as a switch — the user is moving away from whatever
  // is on screen, so an in-flight reply is interrupted.
  if (inflight) inflight.controller.abort();
  resetTurnQueue();
  currentSessionId = session.id;
  setActiveId(session.id);
  renderSessionList();
  renderHistory(session.id);
  // New session = empty document list. `setSessionId` triggers
  // a refresh in `documents.js`.
  Documents.setSessionId(session.id);
  inputEl.focus();
}

function renderSessionList() {
  if (!sessionsListEl) return;
  const sessions = sortedSessions(loadSessions());
  if (window.__nagentSessionList) {
    window.__nagentSessionList.setSessions(sessions, currentSessionId);
    return;
  }
  sessionsListEl.innerHTML = "";
  for (const s of sessions) {
    const li = document.createElement("li");
    li.className = "chat-session-item";
    li.dataset.sessionId = s.id;
    if (s.id === currentSessionId) {
      li.classList.add("chat-session-item--active");
      li.setAttribute("aria-current", "true");
    }
    const titleBtn = document.createElement("button");
    titleBtn.type = "button";
    titleBtn.className = "chat-session-title";
    titleBtn.textContent = s.title || DEFAULT_TITLE;
    titleBtn.title = s.title || DEFAULT_TITLE;
    titleBtn.addEventListener("click", () => switchToSession(s.id));
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "chat-session-delete";
    delBtn.setAttribute("aria-label", `Delete session “${s.title || DEFAULT_TITLE}”`);
    delBtn.title = "Delete session";
    delBtn.textContent = "×";
    delBtn.addEventListener("click", async (ev) => {
      ev.stopPropagation();
      if (!(await window.nagentConfirm(`Delete “${s.title || DEFAULT_TITLE}”?`))) return;
      const wasActive = s.id === currentSessionId;
      deleteSession(s.id);
      // Pick a replacement for the active session if we just deleted
      // it. Otherwise the next mutation would auto-create a new one
      // and the user would see a surprising empty entry appear.
      if (wasActive) {
        const remaining = sortedSessions(loadSessions());
        if (remaining.length > 0) {
          switchToSession(remaining[0].id);
        } else {
          newSession();
        }
      } else {
        renderSessionList();
      }
    });
    li.appendChild(titleBtn);
    li.appendChild(delBtn);
    sessionsListEl.appendChild(li);
  }
}

// ---- Wire up the sidebar --------------------------------------------------

// `#chat-new-session` lives inside `<template id="app-shell-template">`,
// so a module-top-level `document.getElementById` returns `null` and
// a `.addEventListener` would silently no-op — that's the bug behind
// the inert "New chat" button. Same pattern as `wireFormOnce` /
// `wireLocationControlsOnce`: wire inside an `app-shell-mounted`
// handler, with an idempotency guard so a duplicate dispatch from
// `auth.js` does not stack two click handlers on the same button.

let _chatSidebarWired = false;
function wireChatSidebarOnce() {
  if (_chatSidebarWired) return;
  const btn = document.getElementById("chat-new-session");
  if (!btn) return;
  _chatSidebarWired = true;
  btn.addEventListener("click", newSession);
}
window.addEventListener("app-shell-mounted", wireChatSidebarOnce);
// Cached page reload with the shell already in the DOM: wire up
// immediately (the module-top-level code runs before `auth.js` has a
// chance to dispatch the event in that case).
wireChatSidebarOnce();

// The session list itself is rendered by the Vue app in
// `chat-sessions-view.js`; it reports row actions through these
// document-level events. The guard lives on `window` (not in module
// scope) so a shell re-clone does not stack duplicate listeners on
// `document`, which survives the clone.
function wireSessionListEvents() {
  if (window.__nagentSessionListEventsWired) return;
  window.__nagentSessionListEventsWired = true;
  document.addEventListener("nagent:session-switch", (ev) => {
    const id = ev.detail && ev.detail.id;
    if (id) switchToSession(id);
  });
  document.addEventListener("nagent:session-delete", async (ev) => {
    const s = ev.detail || {};
    if (!(await window.nagentConfirm(`Delete “${s.title || DEFAULT_TITLE}”?`))) return;
    const wasActive = s.id === currentSessionId;
    deleteSession(s.id);
    // Pick a replacement for the active session if we just deleted
    // it. Otherwise the next mutation would auto-create a new one
    // and the user would see a surprising empty entry appear.
    if (wasActive) {
      const remaining = sortedSessions(loadSessions());
      if (remaining.length > 0) {
        switchToSession(remaining[0].id);
      } else {
        newSession();
      }
    } else {
      renderSessionList();
    }
  });
}
wireSessionListEvents();

// ---- Wire up the geolocation / timezone controls --------------------------
//
// The chat UI lives inside `<template id="app-shell-template">` and
// only enters the DOM after `auth.js` mounts the shell. Wiring at
// module top-level (the form pattern used to live there too) would
// see `null` for every element here — same trap that `wireFormOnce`
// already works around. We mirror that pattern: re-look the elements
// at wire-time (when the shell is in the DOM) and attach the
// handlers, then trigger the initial paint + boot-time position
// refresh so a cached fix is reflected without a tab click.
//
// The `_wired` guard makes the listener idempotent so a duplicate
// `app-shell-mounted` (e.g. if `auth.js` ever dispatches twice) does
// not stack two `click` listeners on the same button.

/**
 * Reply-language picker change. Persists through the server-side
 * preferences row (the localStorage mirror is updated by
 * `savePreferencesToServer` so a slow PUT never blocks the picker
 * paint). Mirrors the timezone handler — the PUT body always
 * carries the *current* location/timezone/additional_instructions/
 * temperature flags alongside the new language so the row stays in
 * lockstep (see `auth::routes::PutPreferencesBody`).
 */
function handleReplyLanguageChange() {
  const flags = acquireCurrentPreferenceFlags();
  const next = $("chat-reply-language")?.value || "";
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    next || null,
    flags.additional_instructions,
    flags.temperature,
    flags.memory_enabled,
  );
}

/**
 * Settings-tab "Additional instructions" textarea input handler.
 * Persists the new value to `user_preferences.additional_instructions`
 * (debounced by the browser's input-event cadence, which is already
 * friendly for slow typers) and mirrors it to localStorage via
 * `savePreferencesToServer`. Sends the *full* quintuple so the
 * server-side atomic-replace contract is preserved.
 */
function handleSystemInput() {
  const flags = acquireCurrentPreferenceFlags();
  const next = (systemEl?.value ?? "").trim();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    next || null,
    flags.temperature,
    flags.memory_enabled,
  );
}

/**
 * Settings-tab "Temperature" number input handler. Reads the parsed
 * `parseFloat` so we don't store the raw `"0.8000000000000001"`
 * rounding artefact the browser can produce after edits, and so
 * an empty / non-finite value clears the preference (the
 * `additional_instructions: null` analogue for the number type).
 */
function handleTemperatureInput() {
  const flags = acquireCurrentPreferenceFlags();
  const raw = tempEl?.value ?? "";
  const n = Number.parseFloat(raw);
  const next = (raw.trim() !== "" && Number.isFinite(n)) ? n : null;
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    flags.additional_instructions,
    next,
    flags.memory_enabled,
  );
}

/**
 * Settings-tab "Reset to defaults" button. Restores the two LLM
 * inputs to their UI baseline (`""` for instructions, `0.8` for
 * temperature) and writes `null` on the wire so the server keeps
 * SQL `NULL` and the LLM proxy falls back to the upstream model
 * default sampling. Mirrors the destructive-action pattern used
 * elsewhere (Forget my location, Remove integration): explicit
 * user gesture, no surprise wipe.
 */
function handleLlmResetClick() {
  const { system, temperature } = preferenceDefaults();
  if (systemEl) systemEl.value = system;
  if (tempEl) tempEl.value = String(temperature);
  const flags = acquireCurrentPreferenceFlags();
  savePreferencesToServer(
    flags.location,
    flags.timezone,
    flags.reply_language,
    null,
    temperature,
    flags.memory_enabled,
  );
}

let _locationWired = false;
function wireLocationControlsOnce() {
  if (_locationWired) return;
  // Re-query here instead of trusting the module-level `lazyEl`
  // proxies: the listener may fire while the shell is still being
  // cloned (defence in depth — today auth.js dispatches the event
  // AFTER `appendChild`, but the contract is "elements are
  // mountable" rather than "elements exist synchronously").
  const shareBtn = document.getElementById("chat-location-share");
  if (!shareBtn) return;
  _locationWired = true;
  shareBtn.addEventListener("click", handleShareLocationClick);
  document.getElementById("chat-location-pill")
    ?.addEventListener("click", openAdvancedForLocation);
  document.getElementById("chat-location-toggle")
    ?.addEventListener("change", handleLocationToggleChange);
  document.getElementById("chat-location-refresh")
    ?.addEventListener("click", handleLocationRefreshClick);
  document.getElementById("chat-location-forget")
    ?.addEventListener("click", handleLocationForgetClick);
  document.getElementById("chat-timezone-toggle")
    ?.addEventListener("change", handleTimezoneToggleChange);
  document.getElementById("chat-reply-language")
    ?.addEventListener("change", handleReplyLanguageChange);
  // Settings-tab LLM inputs. When the Vue island (settings-llm.js
  // mount on `.settings-llm-defaults`) owns `#chat-system` /
  // `#chat-temperature` / `#settings-llm-reset` via v-model, it also
  // owns persistence — wiring the imperative handlers on top would
  // double-save on every keystroke. The request-build path below
  // still reads `.value` synchronously, which v-model keeps in sync.
  if (!window.__nagentLlmDefaults) {
    // Use the `input` event (not `change`) so every keystroke
    // persists — the server-side row is the source of truth for
    // cross-device sync, and the user expects the value they typed
    // to survive a reload even if they never blur the textarea.
    document.getElementById("chat-system")
      ?.addEventListener("input", handleSystemInput);
    document.getElementById("chat-temperature")
      ?.addEventListener("input", handleTemperatureInput);
    document.getElementById("settings-llm-reset")
      ?.addEventListener("click", handleLlmResetClick);
  }
  // Plan 1791267136806 §7.10: long-term memory opt-in. The toggle
  // shares the existing `savePreferencesToServer` atomic-replace
  // contract — the Settings-tab card is a regular preferences
  // field, just with a richer UI than the location / timezone
  // toggles.
  document.getElementById("chat-memory-toggle")
    ?.addEventListener("change", handleMemoryToggleChange);
  // Elements are now live — paint the cached state and kick off the
  // boot-time position refresh. Both are no-ops on a fresh visit (no
  // cached fix, toggle off).
  //
  // `loadPreferencesFromServer` runs in parallel: it fetches
  // `/api/me/preferences` and, on success, rewrites the
  // localStorage keys the render functions below read from. When
  // it resolves we re-render the toggles so the user sees the
  // server-side choice immediately, not the (possibly stale)
  // localStorage copy from a different device / browser. The
  // reply-language picker is synced the same way so a fresh tab on
  // a device that never visited this account picks up the
  // server-side choice instead of falling back to "Auto".
  loadPreferencesFromServer().then(() => {
    renderLocationUi();
    renderTimezoneUi();
    renderReplyLanguageUi();
    renderLlmSettingsUi();
    renderMemoryUi();
    refreshMemoryList();
  });
  // Reply-language picker bootstrap: seed from the localStorage
  // mirror first (synchronous, runs before the server fetch so
  // there is no "Auto" flash for a returning user on this device),
  // then let `preselectFromBrowser` set it from the browser locale
  // on a fresh visit. `preselectFromBrowser` is a no-op when the
  // picker already has a non-empty value, so the localStorage seed
  // wins on returning visits and the locale sniff wins on first
  // visits. The server fetch (which may differ from either) wins
  // when it resolves — see the `.then()` handler above.
  renderReplyLanguageUi();
  renderLlmSettingsUi();
  renderMemoryUi();
  preselectFromBrowser($("chat-reply-language"));
  renderLocationUi();
  renderTimezoneUi();
  refreshLocationOnBoot();
}

/**
 * Paint the reply-language picker from the cached preference.
 * Called on boot and after every successful fetch; mirrors
 * `renderLocationUi` / `renderTimezoneUi`. The picker keeps its
 * locale-preselected default until the server fetch (or a user
 * click) overwrites it.
 */
function renderReplyLanguageUi() {
  const sel = $("chat-reply-language");
  if (!sel) return;
  const cached = getReplyLanguage();
  // Set the select only if the cached value matches an option —
  // an unknown / unsupported code is left untouched so the user
  // sees their last valid choice and a future code addition
  // re-uses it without a forced migration.
  if (cached && Array.from(sel.options).some((o) => o.value === cached)) {
    sel.value = cached;
  }
}

/// Hydrate the two Settings-tab LLM inputs from the cached
/// preference. Mirrors `renderReplyLanguageUi`'s contract: seed
/// from the localStorage mirror synchronously on boot so the user
/// never sees an empty textarea / a 0.8 default after they've
/// already typed something, then let the boot-time
/// `loadPreferencesFromServer()` fetch overwrite the values from
/// the server-side row (the source of truth for cross-device
/// sync). The request-build path (`streamReply` at lines
/// 2538–2540 / 2563–2564) reads `systemEl.value` and
/// `tempEl.value` synchronously on every turn, so a missing
/// hydration would silently drop the user's instructions and
/// reset temperature to the `<input>` HTML default.
function renderLlmSettingsUi() {
  const sys = acquireSystemPreference();
  const temp = acquireTemperaturePreference();
  if (window.__nagentLlmDefaults) {
    window.__nagentLlmDefaults.hydrate(sys || "", temp);
    return;
  }
  if (systemEl) {
    // Only overwrite the textarea if it is still at its HTML
    // default (empty), so a hydration race never wipes a value
    // the user just typed between `renderLlmSettingsUi` being
    // scheduled and the server fetch resolving.
    if (sys && !systemEl.value) systemEl.value = sys;
  }
  if (tempEl) {
    if (temp !== null && !tempEl.value) tempEl.value = String(temp);
  }
}

window.addEventListener("app-shell-mounted", wireLocationControlsOnce);
// Cached page reload with the shell already in the DOM:
wireLocationControlsOnce();

// ---- Boot ------------------------------------------------------------------

// One-time upgrade from the old single-history layout, then resolve
// the active session. `activeSessionId()` is self-healing — if there
// are zero sessions after migration, it creates one — so the rest of
// the boot path can assume a valid id.
migrateLegacy();
currentSessionId = getActiveId();
activeSessionId(); // validates / falls back / creates, updates sidebar
// `renderSessionList` / `renderHistory` (sidebar + chat bubbles) and
// the geolocation / timezone UI paints all touch DOM elements that
// live inside `<template id="app-shell-template">` and only enter
// `#app-root` once `auth.js` clones the template. Running them here
// would be a pre-mount no-op (and previously triggered a noisy
// `lazyEl` debug). The post-mount paint is owned by
// `rehydrateAfterMount` / `wireLocationControlsOnce`, both wired on
// the `app-shell-mounted` event below. Calling these at top level
// would render against `null` elements — that's the bug behind the
// inert "Refresh my location" / "New chat" buttons.

// Warm the agents banner once on page boot. The Discussion-mode
// model dropdown is warmed by `rehydrateAfterMount` via the
// `subscribeFeatures(loadModels)` subscriber — when `/api/features`
// resolves, `loadModels()` paints the `<select id="chat-model">`
// from `feature("llm_models")` (no separate `/v1/models` request
// from the browser).
loadAgentsBanner();
// Wire the Documents panel (sidebar upload + drag-drop + paste
// handlers). The module is a no-op when the server reports the
// documents feature off — see `documents.js:initDocumentsPanel`.
Documents.initDocumentsPanel();
Documents.setSessionId(currentSessionId);

document.addEventListener("visibilitychange", () => {
  // Re-fetch `/api/features` on tab return in case the server's
  // model list changed while the tab was backgrounded (e.g.
  // a new model appeared on the upstream while the user was away). The
  // `subscribeFeatures(loadModels)` subscriber paints the dropdown
  // when the response resolves; this path is just a nudge to make
  // that happen. The agents banner still has its own fetch
  // (`/v1/agents` is not part of `/api/features`).
  if (!document.hidden) {
    refreshFeatures();
    loadAgentsBanner();
  }
});

// Mode-toggle abort: when the user clicks the Transcript tab while a
// chat reply is streaming (or a turn is queued behind it), tear the
// work down. The voice recording is already stopped by the
// `MutationObserver` inside `AudioCapture` — the view going `hidden`
// triggers `_stop()` on the Discussion instance, which sends
// `StopSession`, closes the WS, pauses the shared VAD, and resets the
// pill. The LLM streaming reply is owned by this module, though, so
// it has no equivalent hook. Without this listener, tokens keep
// arriving on the now-hidden Discussion view, and any user turn that
// was queued (typed and not yet sent through, or transcribed and
// waiting on the in-flight reply) wakes up against a session the
// user has just left.
//
// Symmetry: this mirrors what `switchToSession` / `newSession` /
// `clearChat` already do for intra-mode navigation. Same two-step
// (abort the controller, then `resetTurnQueue`), same rationale for
// writing the "(stopped)" marker via `inflight.sessionId` so the
// partial reply is preserved against the session that was active at
// request start.
//
// We only act on the way *out* of Discussion. Switching back to it
// is a no-op — we already cancelled the in-flight reply on the way
// out, and there is no new work to interrupt.
document.addEventListener("modechange", (e) => {
  // Switching INTO Discussion: the dropdown is already populated by
  // the `subscribeFeatures(loadModels)` subscriber wired in
  // `rehydrateAfterMount`. Switching modes does not change the model
  // list, so no work to do here — we only guard against the (rare)
  // case of a features fetch that has not yet resolved by the time
  // the user toggles modes.
  if (e?.detail?.mode === "discussion") {
    if (!modelsLoaded) loadModels();
    return;
  }
  if (inflight) inflight.controller.abort();
  resetTurnQueue();
});

let slashMenuEl = null;
let slashMatches = [];
let slashActiveIndex = -1;
let slashTokenStart = -1;
let tasksCache = null;

async function fetchTasks(force) {
  if (tasksCache && !force) return tasksCache;
  if (!window.__nagentTasks || typeof window.__nagentTasks.list !== "function") {
    tasksCache = [];
    return tasksCache;
  }
  try {
    tasksCache = await window.__nagentTasks.list();
  } catch (_e) {
    tasksCache = [];
  }
  return tasksCache;
}

document.addEventListener("tasks-changed", () => {
  tasksCache = null;
  fetchTasks(true);
});

function closeSlashMenu() {
  if (slashMenuEl) {
    slashMenuEl.remove();
    slashMenuEl = null;
  }
  slashMatches = [];
  slashActiveIndex = -1;
  slashTokenStart = -1;
}

function currentSlashToken(input) {
  const value = input.value;
  const caret = input.selectionStart != null ? input.selectionStart : value.length;
  const before = value.slice(0, caret);
  const match = before.match(/(?:^|\s)\/([a-z0-9-_]*)$/);
  if (!match) return null;
  const slashPos = caret - match[1].length - 1;
  return { token: match[1], start: slashPos };
}

function renderSlashMenu(input, token, start) {
  const all = tasksCache || [];
  slashMatches = all.filter((p) => p.name.startsWith(token));
  slashTokenStart = start;
  if (slashMatches.length === 0) {
    closeSlashMenu();
    return;
  }
  if (!slashMenuEl) {
    slashMenuEl = document.createElement("ul");
    slashMenuEl.className = "slash-menu";
    slashMenuEl.setAttribute("role", "listbox");
    document.body.appendChild(slashMenuEl);
  }
  slashMenuEl.textContent = "";
  slashActiveIndex = 0;
  slashMatches.forEach((p, i) => {
    const li = document.createElement("li");
    li.setAttribute("role", "option");
    li.dataset.index = String(i);
    const cmd = document.createElement("code");
    cmd.textContent = `/${p.name}`;
    const desc = document.createElement("span");
    desc.textContent = p.blueprint ? `runs blueprint ${p.blueprint}` : "";
    li.appendChild(cmd);
    li.appendChild(desc);
    if (i === slashActiveIndex) li.setAttribute("aria-selected", "true");
    li.addEventListener("mousedown", (e) => {
      e.preventDefault();
      applySlashMatch(p);
    });
    slashMenuEl.appendChild(li);
  });
  const rect = input.getBoundingClientRect();
  slashMenuEl.style.left = `${rect.left}px`;
  slashMenuEl.style.top = `${rect.bottom + 4}px`;
}

function applySlashMatch(p) {
  const input = document.getElementById("chat-input");
  if (!input || slashTokenStart < 0) {
    closeSlashMenu();
    return;
  }
  const value = input.value;
  const before = value.slice(0, slashTokenStart);
  const after = value.slice(slashTokenStart).replace(/^\/[a-z0-9-_]*/, "");
  input.value = before + after;
  closeSlashMenu();
  input.focus();
  if (p.blueprint && window.__nagentBlueprints?.openRun) {
    window.__nagentBlueprints.openRun(p.blueprint, { params: p.params });
  }
}

function wireSlashCommands(input) {
  input.addEventListener("keydown", (e) => {
    if (!slashMenuEl || slashMatches.length === 0) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      e.stopImmediatePropagation();
      slashActiveIndex = (slashActiveIndex + (e.key === "ArrowDown" ? 1 : -1) + slashMatches.length) % slashMatches.length;
      for (const li of slashMenuEl.querySelectorAll("li")) {
        li.setAttribute("aria-selected", String(Number(li.dataset.index) === slashActiveIndex));
      }
    } else if (e.key === "Enter" || e.key === "Tab") {
      e.preventDefault();
      e.stopImmediatePropagation();
      applySlashMatch(slashMatches[slashActiveIndex]);
    } else if (e.key === "Escape") {
      e.stopImmediatePropagation();
      closeSlashMenu();
    }
  });
  input.addEventListener("input", () => {
    const token = currentSlashToken(input);
    if (!token) {
      closeSlashMenu();
      return;
    }
    fetchTasks(false).then(() => {
      if (currentSlashToken(input)?.token === token.token) {
        renderSlashMenu(input, token.token, token.start);
      }
    });
  });
  input.addEventListener("blur", () => {
    setTimeout(closeSlashMenu, 150);
  });
  document.addEventListener("modechange", closeSlashMenu);
}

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
    renderLocationUi();
    renderTimezoneUi();
    renderReplyLanguageUi();
    renderLlmSettingsUi();
    renderMemoryUi();
  },
};

function renderStoryPreviewCard(container, data) {
  const payload = data.payload || {};
  const card = document.createElement("div");
  card.className = "story-preview-card";

  const header = document.createElement("div");
  header.className = "story-preview-header";
  const badge = document.createElement("span");
  badge.className = "story-preview-badge";
  badge.textContent = "Preview — nothing published yet";
  const title = document.createElement("strong");
  title.textContent = payload.name || data.args?.name || "(unnamed story)";
  header.append(badge, title);
  card.appendChild(header);

  const meta = document.createElement("dl");
  meta.className = "story-preview-meta";
  const addMeta = (k, v) => {
    if (v == null || v === "") return;
    const dt = document.createElement("dt");
    dt.textContent = k;
    const dd = document.createElement("dd");
    dd.textContent = String(v);
    meta.append(dt, dd);
  };
  addMeta("Type", payload.story_type);
  addMeta("Template", data.template);
  addMeta("Team", data.team && data.team.name ? data.team.name : data.team?.id);
  addMeta("Workflow state", data.workflow_state && data.workflow_state.name ? data.workflow_state.name : data.workflow_state?.id);
  addMeta("Epic", data.epic_match && data.epic_match.name ? data.epic_match.name : data.epic_match?.epic_id);
  const labels = Array.isArray(payload.labels) ? payload.labels.map((l) => l.name || l).join(", ") : "";
  addMeta("Labels", labels);
  if (meta.childElementCount) card.appendChild(meta);

  if (payload.description) {
    const desc = document.createElement("div");
    desc.className = "story-preview-desc markdown-body";
    desc.innerHTML = renderMarkdown(String(payload.description));
    card.appendChild(desc);
  }

  const argsDetails = document.createElement("details");
  argsDetails.className = "story-preview-args";
  const sum = document.createElement("summary");
  sum.textContent = "Exact payload that would be POSTed";
  const pre = document.createElement("pre");
  pre.textContent = JSON.stringify(payload, null, 2);
  argsDetails.append(sum, pre);
  card.appendChild(argsDetails);

  const actions = document.createElement("div");
  actions.className = "story-preview-actions";
  const publishBtn = document.createElement("button");
  publishBtn.type = "button";
  publishBtn.textContent = "Publish to Shortcut";
  publishBtn.addEventListener("click", () => {
    const argsJson = JSON.stringify(data.args || {});
    sendTyped(
      "Publish the pending story preview: call `shortcut_create_story` with exactly these args "
      + `but \`preview: false\`: ${argsJson}`,
    );
  });
  const refineBtn = document.createElement("button");
  refineBtn.type = "button";
  refineBtn.className = "ghost";
  refineBtn.textContent = "Refine…";
  refineBtn.addEventListener("click", () => {
    const name = payload.name || data.args?.name || "";
    const input = document.getElementById("chat-input");
    if (input) {
      input.value = `Refine the pending story preview "${name}": `;
      input.focus();
    }
  });
  actions.append(publishBtn, refineBtn);
  card.appendChild(actions);

  container.appendChild(card);
}
