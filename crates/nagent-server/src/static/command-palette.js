import { loadSessions, sortedSessions, DEFAULT_TITLE } from "/static/chat-sessions.js";
import { blueprintsView } from "/static/blueprints-view.js";
import { tasksView } from "/static/tasks-view.js";
import { mode as modeApi } from "/static/mode.js";
import { router } from "/static/router.js";

const MODES = [
  ["welcome", "Welcome"],
  ["transcript", "Transcript"],
  ["discussion", "Discussion"],
  ["tasks", "Tasks"],
  ["blueprints", "Blueprints"],
  ["settings", "Settings"],
];

const SETTINGS_SECTIONS = [
  ["privacy", "Privacy & context"],
  ["llm", "LLM"],
  ["integrations", "Integrations"],
  ["mcp", "MCP"],
  ["tools", "Tools"],
];

let commands = [];
let filtered = [];
let activeIndex = 0;

function els() {
  return {
    root: document.getElementById("command-palette"),
    input: document.getElementById("command-palette-input"),
    list: document.getElementById("command-palette-list"),
  };
}

function isOpen() {
  const { root } = els();
  return !!(root && !root.hasAttribute("hidden"));
}

async function apiGet(path) {
  const res = await fetch(path, { credentials: "same-origin" });
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

function baseCommands() {
  const cmds = [];
  const modes = MODES.slice();
  if (modeApi.storiesEnabled()) modes.push(["stories", "Stories"]);
  if (modeApi.prsEnabled()) modes.push(["prs", "PRs"]);
  if (modeApi.remindersEnabled()) modes.push(["reminders", "Reminders"]);
  for (const [mode, label] of modes) {
    cmds.push({
      group: "Go to",
      title: label,
      keywords: `mode view tab navigate ${mode}`,
      run: () => router.go(mode, ""),
    });
  }
  for (const [section, label] of SETTINGS_SECTIONS) {
    cmds.push({
      group: "Settings",
      title: label,
      keywords: `settings section ${section}`,
      run: () => router.go("settings", section),
    });
  }
  cmds.push({
    group: "Chat",
    title: "New chat",
    keywords: "chat conversation session new",
    run: () => document.getElementById("chat-new-session")?.click(),
  });
  for (const s of sortedSessions(loadSessions())) {
    cmds.push({
      group: "Chats",
      title: s.title || DEFAULT_TITLE,
      keywords: `chat session open switch ${s.id}`,
      run: () => document.dispatchEvent(
        new CustomEvent("nagent:session-switch", { detail: { id: s.id } }),
      ),
    });
  }
  return cmds;
}

async function remoteCommands() {
  const cmds = [];
  let tasks = null;
  try { tasks = await tasksView.list(); } catch (_e) { tasks = null; }
  if (!tasks) {
    try { tasks = (await apiGet("/api/tasks")).data || []; } catch (_e) { tasks = []; }
  }
  for (const t of tasks) {
    if (!t || !t.name) continue;
    cmds.push({
      group: "Tasks",
      title: `/${t.name}`,
      keywords: `task run ${t.blueprint || ""} ${t.name}`,
      run: () => blueprintsView.openRun(t.blueprint, { params: t.params }),
    });
  }
  let blueprints = null;
  try { blueprints = await blueprintsView.list(); } catch (_e) { blueprints = null; }
  if (!blueprints) {
    try { blueprints = (await apiGet("/api/blueprints")).data || []; } catch (_e) { blueprints = []; }
  }
  for (const bp of blueprints) {
    if (!bp || !bp.name) continue;
    cmds.push({
      group: "Blueprints",
      title: bp.name,
      keywords: `blueprint editor graph ${bp.description || ""}`,
      run: () => blueprintsView.openEditor(bp.name),
    });
  }
  return cmds;
}

let searchResults = [];
let searchTimer = null;

async function searchEverything(q) {
  if (!q || q.length < 3) {
    searchResults = [];
    return;
  }
  const results = [];
  // N9: message content search through the S4 cross-session endpoint.
  try {
    const resp = await fetch(`/v1/chat/search/messages?q=${encodeURIComponent(q)}`, {
      credentials: "same-origin",
    });
    if (resp.ok) {
      const body = await resp.json();
      for (const m of (body.data || []).slice(0, 10)) {
        results.push({
          group: "Messages",
          title: `${m.session_title}: ${m.snippet.slice(0, 60)}`,
          keywords: `message search ${m.snippet}`,
          run: () => {
            document.dispatchEvent(
              new CustomEvent("nagent:session-switch", { detail: { id: m.session_id } }),
            );
            setTimeout(() => {
              const el = document.querySelector(`[data-message-id="${m.id}"]`);
              if (el) el.scrollIntoView({ block: "center", behavior: "smooth" });
            }, 300);
          },
        });
      }
    }
  } catch (_e) {}
  // N9: skill matches (name / description substring).
  try {
    const resp = await fetch("/api/skills", { credentials: "same-origin" });
    if (resp.ok) {
      const body = await resp.json();
      const ql = q.toLowerCase();
      for (const s of (body.data || [])) {
        if ((s.name || "").toLowerCase().includes(ql)
            || (s.description || "").toLowerCase().includes(ql)) {
          results.push({
            group: "Skills",
            title: s.name,
            keywords: `skill ${s.description || ""}`,
            run: () => router.go("settings", "skills"),
          });
        }
      }
    }
  } catch (_e) {}
  searchResults = results;
}

function scheduleSearch(q) {
  if (searchTimer) clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    searchEverything(q).then(() => {
      if (isOpen()) render();
    });
  }, 200);
}

function paint() {
  const { list } = els();
  if (!list) return;
  const items = list.querySelectorAll(".command-palette-item");
  items.forEach((li, i) => {
    const active = i === activeIndex;
    li.classList.toggle("is-active", active);
    li.setAttribute("aria-selected", String(active));
    if (active) li.scrollIntoView({ block: "nearest" });
  });
}

function render() {
  const { list, input } = els();
  if (!list) return;
  const q = (input?.value || "").trim().toLowerCase();
  filtered = !q
    ? commands
    : commands.filter((c) =>
        `${c.group} ${c.title} ${c.keywords}`.toLowerCase().includes(q));
  if (q && q.length >= 3) {
    filtered = filtered.concat(searchResults);
  }
  if (activeIndex >= filtered.length) activeIndex = Math.max(0, filtered.length - 1);
  list.textContent = "";
  if (!filtered.length) {
    const li = document.createElement("li");
    li.className = "command-palette-empty";
    li.textContent = "No matching command";
    list.appendChild(li);
    return;
  }
  filtered.forEach((c, i) => {
    const li = document.createElement("li");
    li.setAttribute("role", "option");
    li.className = "command-palette-item" + (i === activeIndex ? " is-active" : "");
    li.setAttribute("aria-selected", String(i === activeIndex));
    const g = document.createElement("span");
    g.className = "command-palette-group";
    g.textContent = c.group;
    const t = document.createElement("span");
    t.className = "command-palette-title";
    t.textContent = c.title;
    li.append(g, t);
    li.addEventListener("click", () => runAt(i));
    li.addEventListener("mousemove", () => {
      if (activeIndex !== i) {
        activeIndex = i;
        paint();
      }
    });
    list.appendChild(li);
  });
}

function runAt(i) {
  const c = filtered[i];
  if (!c) return;
  close();
  try {
    c.run();
  } catch (_e) {
  }
}

function move(delta) {
  if (!filtered.length) return;
  activeIndex = (activeIndex + delta + filtered.length) % filtered.length;
  paint();
}

function open() {
  const { root, input } = els();
  if (!root) return;
  root.removeAttribute("hidden");
  root.setAttribute("aria-hidden", "false");
  if (input) {
    input.value = "";
    input.focus();
  }
  commands = baseCommands();
  searchResults = [];
  activeIndex = 0;
  render();
  remoteCommands().then((cmds) => {
    if (!isOpen()) return;
    commands = commands.concat(cmds);
    render();
  });
}

function close() {
  const { root } = els();
  if (!root) return;
  root.setAttribute("hidden", "");
  root.setAttribute("aria-hidden", "true");
}

function wire() {
  const { root, input } = els();
  if (!root || !input) return;
  if (!input.__paletteWired) {
    input.__paletteWired = true;
    input.addEventListener("input", () => {
      activeIndex = 0;
      render();
      scheduleSearch(input.value.trim());
    });
    input.addEventListener("keydown", (e) => {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        move(1);
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        move(-1);
      } else if (e.key === "Enter") {
        e.preventDefault();
        runAt(activeIndex);
      } else if (e.key === "Escape") {
        e.preventDefault();
        close();
      }
    });
  }
  if (!root.__paletteWired) {
    root.__paletteWired = true;
    root.addEventListener("click", (e) => {
      if (e.target === root) close();
    });
  }
}

document.addEventListener("keydown", (e) => {
  if ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === "k" || e.key === "K")) {
    e.preventDefault();
    if (isOpen()) close();
    else open();
    return;
  }
  if (e.key === "Escape" && isOpen()) close();
});

globalThis.addEventListener("app-shell-mounted", wire);
wire();

export const commandPalette = { open, close, isOpen };
