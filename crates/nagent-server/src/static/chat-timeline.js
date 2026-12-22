// Condensed session timeline (plan 1798000000001 U4): one row per
// event (user message, assistant reply, tool call) with timestamp +
// icon; clicking a row switches back to the full view and scrolls to
// the message. Rows come from the server message list (the only
// source carrying the persisted block timeline).

import { getActiveId } from "/static/chat-sessions.js";

const $ = (id) => document.getElementById(id);

let timelineOpen = false;

const ICONS = {
  user: "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zm0 2c-4 0-8 2-8 5v1h16v-1c0-3-4-5-8-5z",
  assistant: "M20 2H4a2 2 0 0 0-2 2v18l4-4h14a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2z",
  tool: "M22.7 19l-9.1-9.1c.9-2.3.4-5-1.5-6.9-2-2-5-2.4-7.4-1.3L9 6 6 9 1.6 4.7C.4 7.1.9 10.1 2.9 12.1c1.9 1.9 4.6 2.4 6.9 1.5l9.1 9.1c.4.4 1 .4 1.4 0l2.3-2.3c.5-.4.5-1.1.1-1.4z",
};

function iconSpan(kind) {
  const span = document.createElement("span");
  span.className = "chat-timeline-icon";
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "14");
  svg.setAttribute("height", "14");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute("d", ICONS[kind]);
  svg.appendChild(path);
  span.appendChild(svg);
  return span;
}

function formatTime(ts) {
  try {
    const d = new Date(ts);
    if (Number.isNaN(d.getTime())) return "";
    return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  } catch (_e) {
    return "";
  }
}

function toolNameOf(block) {
  const p = block && block.payload;
  if (!p || typeof p !== "object") return "tool";
  return (
    (p.function && p.function.name) ||
    p.name ||
    p.tool_name ||
    (typeof p === "string" && p) ||
    "tool"
  );
}

function buildTimelineRows(messages) {
  const rows = [];
  for (const m of messages || []) {
    if (m.role === "user") {
      rows.push({
        id: m.id,
        kind: "user",
        label: "You",
        detail: (m.content || "").slice(0, 80),
        ts: m.ts,
      });
    } else if (m.role === "assistant") {
      if (m.content) {
        rows.push({
          id: m.id,
          kind: "assistant",
          label: "Assistant",
          detail: m.content.slice(0, 80),
          ts: m.ts,
        });
      }
      for (const b of m.blocks || []) {
        if (b.kind !== "tool") continue;
        rows.push({
          id: m.id,
          kind: "tool",
          label: toolNameOf(b),
          detail: "",
          ts: m.ts,
        });
      }
    }
  }
  return rows;
}

function renderTimeline() {
  const container = $("chat-timeline");
  const messagesEl = $("chat-messages");
  if (!container || !messagesEl) return;
  if (!timelineOpen) {
    container.hidden = true;
    messagesEl.hidden = false;
    return;
  }
  container.hidden = false;
  messagesEl.hidden = true;
  container.textContent = "";

  const sessionId = getActiveId();
  if (!sessionId) {
    const p = document.createElement("p");
    p.className = "chat-timeline-empty";
    p.textContent = "No session open.";
    container.appendChild(p);
    return;
  }

  fetch(`/v1/chat/session/${encodeURIComponent(sessionId)}/messages`, {
    credentials: "same-origin",
  })
    .then((r) => (r.ok ? r.json() : { data: [] }))
    .then((body) => {
      const rows = buildTimelineRows(Array.isArray(body?.data) ? body.data : []);
      if (!rows.length) {
        const p = document.createElement("p");
        p.className = "chat-timeline-empty";
        p.textContent = "No events in this session yet.";
        container.appendChild(p);
        return;
      }
      const list = document.createElement("div");
      list.className = "chat-timeline-list";
      for (const row of rows) {
        const rowEl = document.createElement("button");
        rowEl.type = "button";
        rowEl.className = `chat-timeline-row chat-timeline-row--${row.kind}`;
        rowEl.appendChild(iconSpan(row.kind));
        const label = document.createElement("span");
        label.className = "chat-timeline-label";
        label.textContent = row.label;
        rowEl.appendChild(label);
        const detail = document.createElement("span");
        detail.className = "chat-timeline-detail";
        detail.textContent = row.detail;
        rowEl.appendChild(detail);
        const time = document.createElement("span");
        time.className = "chat-timeline-time";
        time.textContent = formatTime(row.ts);
        rowEl.appendChild(time);
        rowEl.addEventListener("click", () => {
          toggleTimeline(false);
          let attempts = 0;
          const tryScroll = () => {
            const el = document.querySelector(
              `[data-message-id="${CSS.escape(row.id)}"]`,
            );
            if (el) {
              el.scrollIntoView({ block: "center", behavior: "smooth" });
              el.classList.add("chat-message--highlight");
              setTimeout(() => el.classList.remove("chat-message--highlight"), 2000);
            } else if (attempts < 20) {
              attempts++;
              setTimeout(tryScroll, 100);
            }
          };
          setTimeout(tryScroll, 100);
        });
        list.appendChild(rowEl);
      }
      container.appendChild(list);
    })
    .catch(() => {});
}

export function toggleTimeline(force) {
  timelineOpen = typeof force === "boolean" ? force : !timelineOpen;
  const btn = $("chat-timeline-toggle");
  if (btn) btn.setAttribute("aria-pressed", String(timelineOpen));
  renderTimeline();
}

export function initChatTimeline() {
  const btn = $("chat-timeline-toggle");
  if (btn && !btn.__timelineWired) {
    btn.__timelineWired = true;
    btn.addEventListener("click", () => toggleTimeline());
  }
  document.addEventListener("nagent:session-switch", () => {
    if (timelineOpen) setTimeout(renderTimeline, 150);
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatTimeline);
} else {
  initChatTimeline();
}
window.addEventListener("app-shell-mounted", initChatTimeline);