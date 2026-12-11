import { AudioCapture } from "/static/audio.js";
import { preselectFromBrowser } from "/static/lang-preselect.js";
import { lsRef } from "/static/vue-support.js";

const __nagentSelfFrontendVersion = "a9daaba7bbe32a82";

const $ = (id) => document.getElementById(id);
const recordBtn   = $("record-btn");
const langSelect  = $("lang-select");
const translateCk = $("translate-check");
const inactivityCk = $("inactivity-check");
const downloadBtn = $("download-btn");
const downloadMenu = $("download-menu");
const clearBtn    = $("clear-btn");
const statusEl    = $("status");
const backendEl   = $("backend-info");
const scopeCanvas = $("voice-graph-transcript-canvas");
const scopeLevel  = $("voice-graph-transcript-level");
const backendVersionEl    = $("backend-version");
const frontendVersionSelf = $("frontend-version-self");
const updateBanner        = $("update-banner");
const updateBannerReload  = $("update-banner-reload");
const updateBannerDismiss = $("update-banner-dismiss");

const transcript = []; 

let cumulativeOffsetMs = 0;

function appendLine(text, lang, latencyMs, segments) {
  const ts = new Date().toLocaleTimeString();
  const latencyLabel =
    typeof latencyMs === "number" && Number.isFinite(latencyMs) && latencyMs >= 0
      ? formatLatency(latencyMs)
      : null;

  window.__nagentTranscript?.push({ text, lang, ts, latencyLabel });
  downloadBtn.disabled = false;
  downloadBtn.hidden = false;
  if (downloadMenu) downloadMenu.removeAttribute("disabled");
  clearBtn.disabled = false;

  const segs = Array.isArray(segments) ? segments : [];
  const absoluteSegments = segs.map((s) => ({
    text: s.text,
    t0_ms: s.t0_ms + cumulativeOffsetMs,
    t1_ms: s.t1_ms + cumulativeOffsetMs,
    rel_t0_ms: s.t0_ms,
    rel_t1_ms: s.t1_ms,
  }));
  transcript.push({
    text,
    lang,
    ts,
    latencyMs,
    segments: absoluteSegments,
  });

  if (segs.length > 0) {
    const chunkEndMs = segs.reduce(
      (acc, s) => (typeof s.t1_ms === "number" && s.t1_ms > acc ? s.t1_ms : acc),
      0,
    );
    cumulativeOffsetMs += chunkEndMs;
  }
}

async function clearTranscript() {
  if (!(await window.nagentConfirm("Clear the transcript?"))) return;
  transcript.length = 0;
  cumulativeOffsetMs = 0;
  window.__nagentTranscript?.clear();
  downloadBtn.disabled = true;
  downloadBtn.hidden = true;
  if (downloadMenu) downloadMenu.setAttribute("disabled", "");
  clearBtn.disabled = true;
}

function formatLatency(ms) {
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

preselectFromBrowser(langSelect);

const INACTIVITY_PREF_KEY = "nagent.audio.inactivityEnabled";
const inactivityPref = lsRef(INACTIVITY_PREF_KEY, "true");
inactivityCk.checked = inactivityPref.value !== "false";
inactivityCk.addEventListener("change", () => {
  inactivityPref.value = inactivityCk.checked ? "true" : "false";
});

clearBtn.addEventListener("click", clearTranscript);

new AudioCapture({
  buttonEl: recordBtn,
  statusEl,
  canvasEl: scopeCanvas,
  levelEl: scopeLevel,
  graphEl: $("voice-graph-transcript"),
  containerEl: document.getElementById("view-transcript"),
  langSelectEl: langSelect,
  translateCheckEl: translateCk,
  inactivityCheckEl: inactivityCk,
  backendInfoEl: backendEl,
  onFinalTranscript: (text, lang, latencyMs, segments) => {
    if (text) appendLine(text, lang, latencyMs, segments);
  },
  onPartialTranscript: (text) => {
    if (text && text.trim()) window.__nagentTranscript?.pushPartial(text);
  },
  onStatusChange: (_text, cls) => {
    if (cls !== "recording") window.__nagentTranscript?.clearPartial();
  },
  onError: (code, message) => {
    appendLine(`[error ${code}] ${message}`, "err");
  },
});

const VERSION_POLL_MS = 5 * 60 * 1000;
let versionPollId = 0;

async function fetchSelfVersion() {
  try {
    const r = await fetch("/static/version.txt", { cache: "no-store" });
    if (!r.ok) throw new Error(`status ${r.status}`);
    const text = (await r.text()).trim();
    if (text) {
      if (window.__nagentSidebar) window.__nagentSidebar.setVersions({ frontend: text });
      else if (frontendVersionSelf) frontendVersionSelf.textContent = text;
    }
  } catch (e) {
    console.warn("could not read self frontend version:", e);
  }
}

async function fetchServerVersion() {
  try {
    const r = await fetch("/api/version", { cache: "no-store" });
    if (!r.ok) throw new Error(`status ${r.status}`);
    const info = await r.json();
    if (typeof info.backend === "string") {
      if (window.__nagentSidebar) window.__nagentSidebar.setVersions({ backend: info.backend });
      else if (backendVersionEl) backendVersionEl.textContent = info.backend;
    }
    if (typeof info.frontend === "string") {
      maybeShowUpdateBanner(info.frontend);
    }
  } catch (e) {
    console.warn("could not read server version:", e);
  }
}

function maybeShowUpdateBanner(serverFrontend) {
  if (typeof serverFrontend !== "string" || !serverFrontend) return;
  const show = __nagentSelfFrontendVersion !== serverFrontend;
  window.__nagentTranscript?.setBanner(show);
}

if (updateBannerReload) {
  updateBannerReload.addEventListener("click", () => location.reload());
}
if (updateBannerDismiss) {
  updateBannerDismiss.addEventListener("click", () => {
    updateBanner?.setAttribute("hidden", "");
  });
}

(async () => {
  await fetchSelfVersion();
  await fetchServerVersion();
  if (!versionPollId) {
    versionPollId = setInterval(fetchServerVersion, VERSION_POLL_MS);
  }

  window.__nagentSidebar?.refreshAuth?.();
})();

function pad2(n) {
  return n < 10 ? `0${n}` : `${n}`;
}

function formatSrtTimestamp(ms) {
  const totalMs = Math.max(0, Math.round(ms));
  const hours = Math.floor(totalMs / 3_600_000);
  const minutes = Math.floor((totalMs % 3_600_000) / 60_000);
  const seconds = Math.floor((totalMs % 60_000) / 1000);
  const millis = totalMs % 1000;
  return `${pad2(hours)}:${pad2(minutes)}:${pad2(seconds)},${pad2(millis)}`;
}

function formatVttTimestamp(ms) {
  return formatSrtTimestamp(ms).replace(",", ".");
}

function buildSrt() {
  const cues = [];
  let index = 1;
  for (const line of transcript) {
    if (!line.segments || line.segments.length === 0) continue;
    for (const seg of line.segments) {
      cues.push(
        `${index}\n${formatSrtTimestamp(seg.t0_ms)} --> ${formatSrtTimestamp(seg.t1_ms)}\n${seg.text}\n`,
      );
      index += 1;
    }
  }

  return cues.join("\n") + (cues.length > 0 ? "\n" : "");
}

function buildVtt() {
  const cues = [];
  for (const line of transcript) {
    if (!line.segments || line.segments.length === 0) continue;
    for (const seg of line.segments) {
      cues.push(
        `${formatVttTimestamp(seg.t0_ms)} --> ${formatVttTimestamp(seg.t1_ms)}\n${seg.text}\n`,
      );
    }
  }

  const body = cues.join("\n");
  return body.length > 0 ? `WEBVTT\n\n${body}\n` : "WEBVTT\n\n";
}

function buildJson() {
  const payload = {
    version: 1,
    segments: transcript.flatMap((line) =>
      (line.segments || []).map((seg) => ({
        text: seg.text,
        t0_ms: seg.t0_ms,
        t1_ms: seg.t1_ms,
        lang: line.lang || null,
        wall_clock_ts: line.ts,
        latency_ms: typeof line.latencyMs === "number" ? line.latencyMs : null,
      })),
    ),
    lines: transcript.map((line) => ({
      text: line.text,
      lang: line.lang || null,
      wall_clock_ts: line.ts,
      latency_ms: typeof line.latencyMs === "number" ? line.latencyMs : null,
      segments: line.segments || [],
    })),
  };
  return JSON.stringify(payload, null, 2) + "\n";
}

function buildTxt() {
  return (
    transcript
      .map((l) => {
        const lat = typeof l.latencyMs === "number" ? ` (${formatLatency(l.latencyMs)})` : "";
        return `${l.ts} [${l.lang || "-"}]${lat} ${l.text}`;
      })
      .join("\n") + "\n"
  );
}

const exporters = {
  txt: { build: buildTxt, mime: "text/plain", ext: "txt", label: "Plain text (.txt)" },
  srt: { build: buildSrt, mime: "application/x-subrip", ext: "srt", label: "SubRip (.srt)" },
  vtt: { build: buildVtt, mime: "text/vtt", ext: "vtt", label: "WebVTT (.vtt)" },
  json: { build: buildJson, mime: "application/json", ext: "json", label: "JSON (.json)" },
};

function exportAs(format) {
  const exp = exporters[format];
  if (!exp) return;
  const blob = new Blob([exp.build()], { type: exp.mime });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `transcript.${exp.ext}`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

if (downloadMenu) {
  downloadMenu.addEventListener("click", (e) => {
    const target = e.target.closest("[data-format]");
    if (!target) return;
    e.preventDefault();
    exportAs(target.dataset.format);

    downloadMenu.removeAttribute("open");
  });
}

downloadBtn.addEventListener("click", () => exportAs("txt"));

function exportCurrentTranscript() {
  if (transcript.length === 0) return;
  exportAs("txt");
}

globalThis.__nagentExportTranscript = exportCurrentTranscript;
