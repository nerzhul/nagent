export const EXPORT_FORMATS = ["md", "json", "html"];

const ISO_TS_RE = /^\d{4}-\d{2}-\d{2}T/;

export function formatMarkdown({ title, messages }) {
  const safeTitle = (title || "Chat export").trim() || "Chat export";
  const out = [`# ${safeTitle}`, ""];
  for (const msg of messages) {
    const role = msg.role || "unknown";
    const ts = formatTs(msg.ts);
    out.push(`### ${role} (${ts})`, "");

    if (role === "assistant" && typeof msg.reasoning === "string" && msg.reasoning) {
      out.push("<details><summary>Reasoning</summary>", "");
      out.push("```text", msg.reasoning, "```", "</details>", "");
    }
    if (role === "assistant" && Array.isArray(msg.tool_calls) && msg.tool_calls.length > 0) {
      if (msg.content) {
        out.push(msg.content, "");
      }
      out.push("<details><summary>Tool calls</summary>", "");
      for (const tc of msg.tool_calls) {
        const name = tc.function?.name || "tool";
        const args = tc.function?.arguments || "";
        out.push(`- \`${name}\``);
        if (args) out.push(`  - args: \`${args}\``);
      }
      out.push("", "</details>", "");
      continue;
    }
    if (msg.content) {
      out.push(msg.content, "");
    }
  }
  return out.join("\n");
}

export function formatJson({ id, title, messages }) {
  return JSON.stringify({
    id: id || null,
    title: title || null,
    exportedAt: new Date().toISOString(),
    messages,
  }, null, 2);
}

const EXPORT_THEME_VARS = [
  "--bg", "--bg-elev", "--bg-elev-2", "--bg-surface", "--fg", "--fg-mute",
  "--accent", "--accent-2", "--ok", "--error", "--warn", "--border", "--code-bg",
];

function currentThemeCss() {
  if (typeof document === "undefined" || typeof getComputedStyle !== "function") return "";
  const cs = getComputedStyle(document.documentElement);
  const decls = EXPORT_THEME_VARS
    .map((n) => [n, cs.getPropertyValue(n).trim()])
    .filter(([, v]) => v)
    .map(([n, v]) => `${n}: ${v};`)
    .join(" ");
  if (!decls) return "";
  const scheme = cs.getPropertyValue("color-scheme").trim() || "dark";
  return `:root { color-scheme: ${scheme}; ${decls} }`;
}

export function formatHtml({ title, messages }) {
  const safeTitle = escapeHtml((title || "Chat export").trim() || "Chat export");
  const body = messages.map((msg) => renderMessageHtml(msg)).join("\n");
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>${safeTitle}</title>
<style>${EXPORT_HTML_CSS}${currentThemeCss()}</style>
</head>
<body>
<header>
  <h1>${safeTitle}</h1>
  <p class="export-meta">Exported ${escapeHtml(new Date().toISOString())}</p>
</header>
<main>
${body}
</main>
</body>
</html>
`;
}

function renderMessageHtml(msg) {
  const role = msg.role || "unknown";
  const ts = formatTs(msg.ts);
  const tsLine = `<p class="chat-message-meta">${escapeHtml(role)} · ${escapeHtml(ts)}</p>`;
  const reasoningBlock = (role === "assistant" && typeof msg.reasoning === "string" && msg.reasoning)
    ? `<details><summary>Reasoning</summary><pre>${escapeHtml(msg.reasoning)}</pre></details>`
    : "";
  let body;
  if (role === "assistant" && Array.isArray(msg.tool_calls) && msg.tool_calls.length > 0) {
    const prose = msg.content ? sanitizeMarkdown(msg.content) : "";
    const tools = msg.tool_calls.map((tc) => {
      const name = escapeHtml(tc.function?.name || "tool");
      const args = escapeHtml(tc.function?.arguments || "");
      return `<li><code>${name}</code>${args ? ` — <code>${args}</code>` : ""}</li>`;
    }).join("");
    body = `${reasoningBlock}${prose}<details><summary>Tool calls</summary><ul>${tools}</ul></details>`;
  } else {
    body = `${reasoningBlock}${sanitizeMarkdown(msg.content || "")}`;
  }
  return `<article class="chat-message chat-${escapeHtml(role)}">${tsLine}${body}</article>`;
}

function sanitizeMarkdown(md) {
  if (typeof window !== "undefined" && window.marked && window.DOMPurify) {
    const raw = window.marked.parse(md, { breaks: true, gfm: true });
    return window.DOMPurify.sanitize(raw, { ADD_ATTR: ["target", "rel"] });
  }
  return `<p>${escapeHtml(md).replace(/\n/g, "<br>")}</p>`;
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({
    "&": "&amp;",
    "<": "&lt;",
    ">": "&gt;",
    "\"": "&quot;",
    "'": "&#39;",
  }[c]));
}

function formatTs(ts) {
  if (ts == null) return "unknown";

  if (typeof ts === "number") return new Date(ts).toISOString();
  if (typeof ts === "string") {
    if (ISO_TS_RE.test(ts)) return ts;
    const n = Number(ts);
    if (Number.isFinite(n)) return new Date(n).toISOString();
    return ts;
  }
  return String(ts);
}

export function filenameFor(title, ext, now = new Date()) {
  const safe = (title || "chat")
    .replace(/[^a-z0-9-_]+/gi, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 40) || "chat";
  const pad = (n) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}`;
  return `${safe}-${stamp}.${ext}`;
}

export function downloadBlob(content, mime, filename) {
  if (typeof document === "undefined") return;
  const blob = new Blob([content], { type: `${mime};charset=utf-8` });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.rel = "noopener";

  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);

  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

const EXPORT_HTML_CSS = `
:root {
  color-scheme: dark;
  --bg: #1a1a1a;
  --bg-elev: #232323;
  --fg: #e6e6e6;
  --fg-mute: #9aa0a6;
  --border: #3a3a3a;
  --accent: #4a90e2;
  --error: #d35a5a;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
}
body { background: var(--bg); color: var(--fg); margin: 0; padding: 0 0 4rem; }
header { padding: 1.5rem 2rem 1rem; border-bottom: 1px solid var(--border); }
header h1 { margin: 0; font-size: 1.4rem; }
.export-meta { color: var(--fg-mute); margin: 0.25rem 0 0; font-size: 0.85rem; }
main { max-width: 50rem; margin: 0 auto; padding: 1.5rem 1rem; }
.chat-message { background: var(--bg-elev); border: 1px solid var(--border); border-radius: 8px; padding: 0.85rem 1rem; margin: 0 0 0.75rem; }
.chat-message.chat-user { background: var(--bg-elev); }
.chat-message.chat-assistant { background: #1f2530; }
.chat-message-meta { color: var(--fg-mute); font-size: 0.78rem; margin: 0 0 0.4rem; text-transform: uppercase; letter-spacing: 0.04em; }
.chat-message pre { background: #0e0e0e; padding: 0.7rem; border-radius: 6px; overflow-x: auto; }
.chat-message code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9em; }
.chat-message a { color: var(--accent); }
.chat-message details { margin-top: 0.5rem; }
.chat-message summary { cursor: pointer; color: var(--fg-mute); }
`;
