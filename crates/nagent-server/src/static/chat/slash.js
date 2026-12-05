import { currentSlashToken } from "/static/chat/text.js";
import { markdownToHtml } from "/static/vue-components.js";

let sendTypedFn = () => {};
export function initSlashCommands(deps) {
  sendTypedFn = deps.sendTyped;
}

let slashMenuEl = null;
let slashMatches = [];
let slashActiveIndex = -1;
let slashTokenStart = -1;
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

export function closeSlashMenu() {
  if (slashMenuEl) {
    slashMenuEl.remove();
    slashMenuEl = null;
  }
  slashMatches = [];
  slashActiveIndex = -1;
  slashTokenStart = -1;
}

export function renderSlashMenu(input, token, start) {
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

export function applySlashMatch(p) {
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

export function wireSlashCommands(input) {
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
      input.focus();
    }
  });
  actions.append(publishBtn, refineBtn);
  card.appendChild(actions);

  container.appendChild(card);
}
