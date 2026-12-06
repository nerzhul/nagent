import { reactive } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { currentSlashToken } from "/static/chat/text.js";
import { markdownToHtml } from "/static/vue-components.js";

// Slash-command menu for the composer (6c-4): the menu itself is a
// `v-for` component in chat-composer-view.js; this module owns the
// reactive state + the input matching logic. `applySlashMatch` writes
// the textarea value directly and re-syncs the composer's v-model via
// a `nagent:composer-set-text` event.

let sendTypedFn = () => {};
export function initSlashCommands(deps) {
  sendTypedFn = deps.sendTyped;
}

let tasksCache = null;

export async function fetchTasks(force) {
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

export const slashState = reactive({
  open: false,
  matches: [],
  activeIndex: 0,
  tokenStart: -1,
});

export function closeSlashMenu() {
  slashState.open = false;
  slashState.matches = [];
  slashState.activeIndex = -1;
  slashState.tokenStart = -1;
}

export function applySlashMatch(p) {
  const input = document.getElementById("chat-input");
  if (!input || slashState.tokenStart < 0) {
    closeSlashMenu();
    return;
  }
  const value = input.value;
  const before = value.slice(0, slashState.tokenStart);
  const after = value.slice(slashState.tokenStart).replace(/^\/[a-z0-9-_]*/, "");
  const next = before + after;
  input.value = next;
  document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
    detail: { text: next },
  }));
  closeSlashMenu();
  input.focus();
  if (p.blueprint && window.__nagentBlueprints?.openRun) {
    window.__nagentBlueprints.openRun(p.blueprint, { params: p.params });
  }
}

export function updateSlash(input) {
  const token = currentSlashToken(input);
  if (!token) {
    closeSlashMenu();
    return;
  }
  fetchTasks(false).then(() => {
    if (currentSlashToken(input)?.token === token.token) {
      const all = tasksCache || [];
      slashState.matches = all.filter((p) => p.name.startsWith(token.token));
      slashState.tokenStart = token.start;
      slashState.activeIndex = 0;
      slashState.open = slashState.matches.length > 0;
    }
  });
}

// Returns true when the key was consumed by the menu.
export function slashKeydown(e) {
  if (!slashState.open || slashState.matches.length === 0) return false;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    e.stopImmediatePropagation();
    slashState.activeIndex = (slashState.activeIndex + (e.key === "ArrowDown" ? 1 : -1) + slashState.matches.length) % slashState.matches.length;
    return true;
  }
  if (e.key === "Enter" || e.key === "Tab") {
    e.preventDefault();
    e.stopImmediatePropagation();
    applySlashMatch(slashState.matches[slashState.activeIndex]);
    return true;
  }
  if (e.key === "Escape") {
    e.stopImmediatePropagation();
    closeSlashMenu();
    return true;
  }
  return false;
}

export function renderStoryPreviewCard(container, data) {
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
    desc.innerHTML = markdownToHtml(String(payload.description));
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
    sendTypedFn(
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
      document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
        detail: { text: input.value },
      }));
      input.focus();
    }
  });
  actions.append(publishBtn, refineBtn);
  card.appendChild(actions);

  container.appendChild(card);
}
