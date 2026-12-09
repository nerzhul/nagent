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

export function setContextUsage(usage) {
  const el = pill();
  if (!el || !usage) return;
  const promptTokens = Number(usage.prompt_tokens);
  if (!Number.isFinite(promptTokens)) return;
  const window = Number.isFinite(Number(usage.window)) ? Number(usage.window) : null;
  const pct = Number.isFinite(Number(usage.pct)) ? Number(usage.pct) : null;
  const estimated = Boolean(usage.estimated);

  const prefix = estimated ? "~" : "";
  let text = `ctx ${prefix}${formatTokens(promptTokens)}`;
  if (window) text += ` / ${formatTokens(window)}`;
  if (pct != null) text += ` · ${Math.min(999, Math.round(pct))}%`;

  const label = pillText();
  if (label) label.textContent = text;
  const fill = pillFill();
  if (fill) fill.style.width = `${pct == null ? 0 : Math.max(0, Math.min(100, pct))}%`;
  el.dataset.tone = toneFor(pct);
  el.hidden = false;
  el.title = estimated
    ? "Estimated from message size: the upstream reports no token usage."
    : "Context window used by the last round";
}

export function clearContextUsage() {
  const el = pill();
  if (!el) return;
  el.hidden = true;
  el.removeAttribute("data-tone");
  const label = pillText();
  if (label) label.textContent = "";
  const fill = pillFill();
  if (fill) fill.style.width = "0%";
}
