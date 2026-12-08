import { nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";

// Reasoning trace (thinking) rendering, shared by the two places a
// bubble is drawn: the imperative streaming island in `chat/stream.js`
// and the committed bubbles in `chat-messages-view.js` (through the
// `ReasoningDetails` component). Both build the same DOM shape so the
// pill does not jump when the stream ends and the vdom takes over:
//
//   <details class="chat-message__reasoning" data-live="live">
//     <summary>
//       <span class="rz__icon">…</span>   sparkle, pulses while thinking
//       <span class="rz__label">…</span>  live line / "Thought for 9s"
//       <span class="rz__time">6s</span>  live counter only
//       <span class="rz__chev">›</span>
//     </summary>
//     <div class="chat-message__reasoning-body">…</div>
//   </details>
//
// The chain-of-thought is never the answer, so the body only exists
// once the user opens the pill — while collapsed, per-token writes are
// limited to the one live label line.

/** Line shown while the model thinks but no visible answer has started. */
export const THINKING_LABEL = "Thinking…";

/**
 * Collapse whitespace and strip the light markdown a reasoning stream
 * tends to carry (`**bold**`, list bullets, numbering) so one line of
 * it fits the pill. Falls back to the tail of the text so the reader
 * sees what is being thought *now*, not the opening sentence that
 * stopped moving ten seconds ago.
 */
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

/** "9s" / "1m 04s"; null when the span is too short to be worth saying. */
export function formatThoughtDuration(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 1000) return null;
  const total = Math.round(ms / 1000);
  return total < 60
    ? `${total}s`
    : `${Math.floor(total / 60)}m ${String(total % 60).padStart(2, "0")}s`;
}

/** Pill label for a committed (or finished streaming) trace. */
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

/**
 * Build the pill for a live stream. `startedAt` seeds the counter so it
 * shows the whole wait, not the time since the first token.
 */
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

  const state = {
    text: "",
    label: THINKING_LABEL,
    startedAt: Number.isFinite(startedAt) ? startedAt : Date.now(),
    finishedMs: null,
  };

  // Re-render the collapsed summary lazily: rebuilding innerHTML on
  // every SSE delta would restart the CSS pulse of the sparkle.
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

  // While collapsed the body still has to *carry* the text so an
  // expanded pill is instantly complete, but its layout cost is nil.
  const renderBody = () => {
    if (body.textContent !== state.text) body.textContent = state.text;
  };

  return {
    el: details,
    /** Follow the stream: latest thought line while the answer has not started. */
    append(delta) {
      state.text += delta;
      if (state.finishedMs === null) state.label = lastReasoningLine(state.text) || THINKING_LABEL;
      paint();
      if (details.open) renderBody();
    },
    /** The visible answer started: the pill stops thinking and pins its duration. */
    settle(startedAtValue) {
      if (state.finishedMs !== null) return;
      state.finishedMs = Math.max(0, Date.now() - (startedAtValue ?? state.startedAt));
      state.label = settledReasoningLabel(state.finishedMs);
      paint();
    },
    /** Drop the live counter and the label, even if the stream ends early. */
    finish(startedAtValue) {
      if (state.finishedMs === null) this.settle(startedAtValue);
      details.dataset.live = "false";
      renderBody();
    },
    isOpen: () => details.open,
    text: () => state.text,
  };
}

/**
 * Mount helper for the committed bubbles: same DOM as the streaming
 * island, positioned first, so the swap at stream end is invisible.
 */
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
