import { nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { expandReasoningByDefault } from "/static/chat/reasoning-prefs.js";

export const THINKING_LABEL = "Thinking…";

export function lastReasoningLine(text, max = 110) {
  const paragraphs = String(text ?? "")
    .split(/\r?\n/)
    .map((line) => line
      .replace(/^[\s>*#\-•\d.]+/, "")
      .replace(/[*_`]/g, "")
      .replace(/\s+/g, " ")
      .trim())
    .filter(Boolean);
  const line = paragraphs.at(-1) ?? "";
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

export function formatThoughtDuration(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 1000) return null;
  const total = Math.round(ms / 1000);
  return total < 60
    ? `${total}s`
    : `${Math.floor(total / 60)}m ${String(total % 60).padStart(2, "0")}s`;
}

export function settledReasoningLabel(ms) {
  const took = formatThoughtDuration(ms);
  return took ? `Thought for ${took}` : "Reasoning";
}

const SVG_NS = "http://www.w3.org/2000/svg";
const ICON_PATH = "M12 3.2l1.9 4.7 4.7 1.9-4.7 1.9L12 16.9l-1.9-5.2-4.7-1.9 4.7-1.9L12 3.2z"
  + "M18.4 15.2l.9 2.2 2.2.9-2.2.9-.9 2.2-.9-2.2-2.2-.9 2.2-.9.9-2.2z";

function sparkleIcon() {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "13");
  svg.setAttribute("height", "13");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  svg.classList.add("rz__spark");
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("fill", "currentColor");
  path.setAttribute("d", ICON_PATH);
  svg.appendChild(path);
  return svg;
}

export function createLiveReasoningBlock(startedAt) {
  const details = document.createElement("details");
  details.className = "chat-message__reasoning";

  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "rz__icon";
  icon.setAttribute("aria-hidden", "true");
  icon.appendChild(sparkleIcon());
  const label = document.createElement("span");
  label.className = "rz__label";
  label.textContent = THINKING_LABEL;
  const time = document.createElement("span");
  time.className = "rz__time";
  const chev = document.createElement("span");
  chev.className = "rz__chev";
  chev.setAttribute("aria-hidden", "true");
  chev.textContent = "›";
  summary.append(icon, label, time, chev);

  const body = document.createElement("div");
  body.className = "chat-message__reasoning-body";
  body.tabIndex = 0;
  body.setAttribute("aria-label", "Model reasoning");

  details.append(summary, body);
  details.dataset.live = "true";
  details.open = false;

  let userToggled = false;
  summary.addEventListener("click", () => {
    userToggled = true;
  });

  const state = {
    text: "",
    label: THINKING_LABEL,
    startedAt: Number.isFinite(startedAt) ? startedAt : Date.now(),
    finishedMs: null,
  };

  const paint = () => {
    label.textContent = state.label;
    const live = state.finishedMs === null;
    details.dataset.live = live ? "true" : "false";
    if (live) {
      time.textContent = formatThoughtDuration(Date.now() - state.startedAt) ?? "";
      time.hidden = time.textContent === "";
    } else {
      time.textContent = "";
      time.hidden = true;
    }
  };
  paint();

  const renderBody = () => {
    if (body.textContent !== state.text) body.textContent = state.text;
  };

  return {
    el: details,

    append(delta) {
      state.text += delta;
      if (state.finishedMs === null) state.label = lastReasoningLine(state.text) || THINKING_LABEL;
      // Re-open on every new live delta unless the user collapsed it by
      // hand: tool rounds force-collapse the pill, and without this the
      // rest of the turn would stream thinking invisibly.
      if (state.finishedMs === null && !userToggled && !details.open) {
        details.open = true;
      }
      paint();
      if (details.open) renderBody();
    },

    settle(startedAtValue) {
      if (state.finishedMs !== null) return;
      state.finishedMs = Math.max(0, Date.now() - (startedAtValue ?? state.startedAt));
      state.label = settledReasoningLabel(state.finishedMs);
      if (!userToggled && !expandReasoningByDefault()) details.open = false;
      paint();
    },

    finish(startedAtValue) {
      if (state.finishedMs === null) this.settle(startedAtValue);
      details.dataset.live = "false";
      renderBody();
    },
    isOpen: () => details.open,
    text: () => state.text,
  };
}

export function mountSettledReasoning(hostEl, text, durationMs) {
  if (!hostEl || !text) return null;
  nextTick(() => {
    const details = document.createElement("details");
    details.className = "chat-message__reasoning";
    details.dataset.live = "false";
    const summary = document.createElement("summary");
    const icon = document.createElement("span");
    icon.className = "rz__icon";
    icon.setAttribute("aria-hidden", "true");
    icon.appendChild(sparkleIcon());
    const label = document.createElement("span");
    label.className = "rz__label";
    label.textContent = settledReasoningLabel(durationMs);
    const chev = document.createElement("span");
    chev.className = "rz__chev";
    chev.setAttribute("aria-hidden", "true");
    chev.textContent = "›";
    summary.append(icon, label, chev);
    const body = document.createElement("div");
    body.className = "chat-message__reasoning-body";
    body.tabIndex = 0;
    body.setAttribute("aria-label", "Model reasoning");
    body.textContent = text;
    details.append(summary, body);
    hostEl.insertBefore(details, hostEl.firstChild);
  });
  return null;
}
