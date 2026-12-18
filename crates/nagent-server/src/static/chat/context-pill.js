import { isWired, markWired } from "/static/wired.js";

const pill = () => document.getElementById("chat-context-pill");
const pillText = () => document.getElementById("chat-context-pill-text");
const pillFill = () => document.getElementById("chat-context-pill-fill");

function formatTokens(n) {
  if (!Number.isFinite(n) || n < 0) return "0";
  if (n < 1000) return String(Math.round(n));
  if (n < 10_000) return `${(n / 1000).toFixed(1)}k`;
  if (n < 1_000_000) return `${Math.round(n / 1000)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}

function toneFor(pct) {
  if (pct == null) return "neutral";
  if (pct >= 95) return "critical";
  if (pct >= 80) return "warn";
  return "neutral";
}

function formatLatency(ms) {
  if (!Number.isFinite(ms) || ms < 0) return "";
  return ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${Math.round(ms)}ms`;
}

let roundLatencyMs = null;

export function setRoundLatency(ms) {
  if (ms == null) {
    roundLatencyMs = null;
    return;
  }
  const n = Number(ms);
  roundLatencyMs = Number.isFinite(n) && n >= 0 ? n : null;
}

async function requestCompact(el) {
  if (el?.dataset.suggest !== "1") return;
  try {
    const { getServerSessionId } = await import("/static/chat/server-sync.js");
    const sid = await getServerSessionId();
    if (!sid) return;
    const csrf = window.nagentAuth?.csrfHeaders?.() || {};
    await fetch(`/v1/chat/session/${encodeURIComponent(sid)}/compact`, {
      method: "POST",
      headers: { "Content-Type": "application/json", ...csrf },
      body: "{}",
    });
  } catch (_e) {}
}

function wireCompactClick(el) {
  if (isWired(el)) return;
  markWired(el);
  el.addEventListener("click", () => requestCompact(el));
}

export function setContextUsage(usage) {
  const el = pill();
  if (!el || !usage) return;
  const promptTokens = Number(usage.prompt_tokens);
  if (!Number.isFinite(promptTokens)) return;
  const window = typeof usage.window === "number" && Number.isFinite(usage.window) && usage.window > 0
    ? usage.window
    : null;
  const pct = typeof usage.pct === "number" && Number.isFinite(usage.pct) ? usage.pct : null;
  const estimated = Boolean(usage.estimated);
  const suggest = Boolean(usage.suggest_compact);

  const prefix = estimated ? "~" : "";
  let text = `ctx ${prefix}${formatTokens(promptTokens)}`;
  if (window) text += ` / ${formatTokens(window)}`;
  if (pct != null) text += ` · ${Math.min(999, Math.round(pct))}%`;
  const latency = formatLatency(roundLatencyMs);
  if (latency) text += ` · ${latency}`;

  const label = pillText();
  if (label) label.textContent = text;
  const fill = pillFill();
  if (fill) fill.style.width = `${pct == null ? 0 : Math.max(0, Math.min(100, pct))}%`;
  el.dataset.tone = toneFor(pct);
  el.dataset.suggest = suggest ? "1" : "0";
  el.style.cursor = suggest ? "pointer" : "";
  el.hidden = false;
  el.title = suggest
    ? "Context near the limit: click to compact the history now."
    : estimated
      ? "Estimated from message size: the upstream reports no token usage."
      : "Context window used by the last round";
  wireCompactClick(el);
}

export function clearContextUsage() {
  roundLatencyMs = null;
  const el = pill();
  if (!el) return;
  el.hidden = true;
  el.removeAttribute("data-tone");
  el.removeAttribute("data-suggest");
  el.style.cursor = "";
  const label = pillText();
  if (label) label.textContent = "";
  const fill = pillFill();
  if (fill) fill.style.width = "0%";
}
