// Smart composer suggestions (plan 1798000000001 U6): ghost chips
// above the composer input derived from the previous session topic
// (local history) and configured integrations (GitHub PRs, email
// inbox). Chips are dismissible for the browser session
// (`sessionStorage`); clicking a chip switches session or prefills
// the composer.

import { getActiveId, loadHistory, loadSessions, sortedSessions } from "/static/chat-sessions.js";

const $ = (id) => document.getElementById(id);
const DISMISS_KEY = "nagent.chat.suggestions.dismissed";

function getDismissed() {
  try {
    return JSON.parse(sessionStorage.getItem(DISMISS_KEY) || "[]");
  } catch (_e) {
    return [];
  }
}

function dismissSuggestion(id) {
  const d = getDismissed();
  if (!d.includes(id)) d.push(id);
  try {
    sessionStorage.setItem(DISMISS_KEY, JSON.stringify(d));
  } catch (_e) {}
}

function buildTopicSuggestions(dismissed) {
  const suggestions = [];
  const sessionId = getActiveId();
  const sessions = sortedSessions(loadSessions()).filter((s) => s.id !== sessionId);
  if (sessions.length > 0) {
    const prev = sessions[0];
    // The history cache is in-memory per page lifetime: for a session
    // never opened on this page it is empty, so fall back to the
    // server-synced session title (derived from the first user
    // message) to keep the chip useful.
    const history = loadHistory(prev.id);
    const lastUser = [...history].reverse().find((m) => m.role === "user");
    const topic = (lastUser && lastUser.content) || prev.title || "";
    if (topic) {
      const id = `prev-topic:${prev.id}`;
      if (!dismissed.includes(id)) {
        suggestions.push({
          id,
          label: `Continue: ${topic}${topic.length > 60 ? "…" : ""}`,
          action: () => {
            document.dispatchEvent(
              new CustomEvent("nagent:session-switch", { detail: { id: prev.id } }),
            );
          },
        });
      }
    }
  }
  return suggestions;
}

function addChip(id, label, onClick) {
  const container = $("chat-suggestions");
  if (!container) return;
  const chip = document.createElement("span");
  chip.className = "chat-suggestion-chip";
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "chat-suggestion-chip-label";
  btn.textContent = label;
  btn.addEventListener("click", onClick);
  const close = document.createElement("button");
  close.type = "button";
  close.className = "chat-suggestion-chip-close";
  close.setAttribute("aria-label", "Dismiss suggestion");
  close.textContent = "×";
  close.addEventListener("click", () => {
    dismissSuggestion(id);
    chip.remove();
    if (!container.children.length) container.hidden = true;
  });
  chip.append(btn, close);
  container.appendChild(chip);
  container.hidden = false;
}

function prefillPrompt(prompt) {
  const input = $("chat-input");
  if (input) {
    input.value = prompt;
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.focus();
  }
}

function renderSuggestions() {
  const container = $("chat-suggestions");
  if (!container) return;
  container.textContent = "";
  container.hidden = true;
  const dismissed = getDismissed();
  for (const s of buildTopicSuggestions(dismissed)) {
    addChip(s.id, s.label, s.action);
  }
  // Integration chips: only surface services the caller has
  // actually configured (`GET /api/integrations` → `configured`).
  fetch("/api/integrations", { credentials: "same-origin" })
    .then((r) => (r.ok ? r.json() : { data: [] }))
    .then((body) => {
      const rows = Array.isArray(body?.data) ? body.data : [];
      const configured = (prefix) =>
        rows.some((r) => r && typeof r.id === "string" && r.id.startsWith(prefix) && r.configured === true);
      if (!dismissed.includes("github-prs") && configured("github")) {
        addChip("github-prs", "Check pending PRs", () =>
          prefillPrompt("List my open pull requests and summarize their CI status."),
        );
      }
      if (!dismissed.includes("email-inbox") && configured("email_")) {
        addChip("email-inbox", "Summarize inbox", () =>
          prefillPrompt("Summarize my latest inbox messages."),
        );
      }
    })
    .catch(() => {});
}

export function initChatSuggestions() {
  renderSuggestions();
  document.addEventListener("nagent:session-switch", () => {
    setTimeout(renderSuggestions, 300);
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatSuggestions);
} else {
  initChatSuggestions();
}
window.addEventListener("app-shell-mounted", initChatSuggestions);