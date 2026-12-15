import { watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store } from "/static/store.js";

const stripEl = () => document.getElementById("chat-todo-strip");
const headEl = () => document.getElementById("chat-todo-strip-head");
const titleEl = () => document.getElementById("chat-todo-strip-title");
const progressEl = () => document.getElementById("chat-todo-strip-progress");
const listEl = () => document.getElementById("chat-todo-strip-list");

let items = [];
let progress = "";
let sid = null;

function openKey(sessionId) {
  return `nagent.chat.todoStripOpen.${sessionId}`;
}

function isOpen() {
  if (!sid) return false;
  try {
    return localStorage.getItem(openKey(sid)) === "1";
  } catch (_e) {
    return false;
  }
}

function currentItem() {
  return (
    items.find((i) => i.status === "in_progress") ||
    items.find((i) => i.status === "pending") ||
    items[items.length - 1] ||
    null
  );
}

function render() {
  const strip = stripEl();
  if (!strip) return;
  todoBtn()?.classList.toggle("has-items", Boolean(sid) && items.length > 0);
  if (!sid || !items.length) {
    strip.hidden = true;
    return;
  }
  strip.hidden = false;
  const done = items.filter((i) => i.status === "completed").length;
  const title = titleEl();
  if (title) title.textContent = `Todo ${done}/${items.length}`;
  const progressNode = progressEl();
  if (progressNode) progressNode.textContent = progress || "";
  const open = isOpen();
  const head = headEl();
  if (head) head.setAttribute("aria-expanded", open ? "true" : "false");
  const nowEl = document.getElementById("chat-todo-strip-now");
  if (nowEl) {
    const current = currentItem();
    nowEl.textContent = current
      ? `${current.status === "completed" ? "✓" : current.status === "in_progress" ? "▶" : "·"} ${current.content || ""}`
      : "";
  }
  const list = listEl();
  if (list) {
    list.hidden = !open;
    buildRows(list);
  }
  renderPop();
}

function buildRows(target) {
  if (!target) return;
  target.textContent = "";
  if (!items.length) {
    const li = document.createElement("li");
    li.className = "chat-todo-strip-item is-empty";
    const text = document.createElement("span");
    text.textContent = "No todo list in this session yet.";
    li.append(text);
    target.append(li);
    return;
  }
  for (const item of items) {
    const li = document.createElement("li");
    li.className = "chat-todo-strip-item";
    if (item.status === "completed") li.classList.add("is-done");
    if (item.status === "in_progress") li.classList.add("is-active");
    const glyph = document.createElement("span");
    glyph.className = "chat-todo-strip-glyph";
    glyph.textContent =
      item.status === "completed" ? "✓" : item.status === "in_progress" ? "▶" : "·";
    const text = document.createElement("span");
    text.className = "chat-todo-strip-text";
    text.textContent = item.content || "";
    li.append(glyph, text);
    target.append(li);
  }
}

function popEl() {
  return document.getElementById("chat-todo-pop");
}

function todoBtn() {
  return document.getElementById("chat-todo-btn");
}

function renderPop() {
  const pop = popEl();
  if (!pop || pop.hidden) return;
  const done = items.filter((i) => i.status === "completed").length;
  const title = document.getElementById("chat-todo-pop-title");
  if (title) title.textContent = `Todo ${done}/${items.length}`;
  const progressNode = document.getElementById("chat-todo-pop-progress");
  if (progressNode) progressNode.textContent = progress || "";
  buildRows(document.getElementById("chat-todo-pop-list"));
}

function openPop() {
  const btn = todoBtn();
  const pop = popEl();
  if (!btn || !pop) return;
  const rect = btn.getBoundingClientRect();
  pop.style.top = `${rect.bottom + 6}px`;
  pop.style.right = `${Math.max(8, window.innerWidth - rect.right)}px`;
  pop.hidden = false;
  btn.setAttribute("aria-expanded", "true");
  renderPop();
}

function closePop() {
  const pop = popEl();
  const btn = todoBtn();
  if (pop) pop.hidden = true;
  if (btn) btn.setAttribute("aria-expanded", "false");
}

function lastTodoFromHistory() {
  const records = store.chat.messages || [];
  let found = null;
  for (const rec of records) {
    const results = rec && rec.tool_results;
    if (!results) continue;
    for (const key of Object.keys(results)) {
      const entry = results[key];
      if (!entry || entry.name !== "todo_write" || entry.ok !== true) continue;
      try {
        const parsed = JSON.parse(entry.content || "");
        const data = parsed && parsed.data;
        if (data && Array.isArray(data.items) && data.items.length > 0) {
          found = data;
        }
      } catch (_e) {}
    }
  }
  return found;
}

async function hydrate() {
  if (!sid) {
    items = [];
    progress = "";
    render();
    return;
  }
  const requested = sid;
  try {
    const resp = await fetch(`/v1/chat/session/${requested}/todos`, {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    });
    if (!resp.ok || sid !== requested) return;
    const body = await resp.json();
    const data = body && body.data;
    items = Array.isArray(data && data.items) ? data.items : [];
    progress = (data && data.progress) || "";
  } catch (_e) {
    if (sid !== requested) return;
    items = [];
    progress = "";
  }
  if (!items.length) {
    const fallback = lastTodoFromHistory();
    if (fallback) {
      items = fallback.items;
      progress = fallback.progress || "";
    }
  }
  render();
}

function onSessionChanged(next) {
  sid = next || null;
  hydrate();
}

todoBtn()?.addEventListener("click", (ev) => {
  ev.stopPropagation();
  const pop = popEl();
  if (pop && !pop.hidden) closePop();
  else openPop();
});

document.addEventListener("click", (ev) => {
  const pop = popEl();
  if (!pop || pop.hidden) return;
  const btn = todoBtn();
  if (pop.contains(ev.target) || (btn && btn.contains(ev.target))) return;
  closePop();
});

document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape") closePop();
});

headEl()?.addEventListener("click", () => {
  if (!sid) return;
  const next = !isOpen();
  try {
    if (next) localStorage.setItem(openKey(sid), "1");
    else localStorage.removeItem(openKey(sid));
  } catch (_e) {}
  render();
});

document.addEventListener("nagent:session-switch", (ev) => {
  onSessionChanged(ev?.detail?.id || null);
});

document.addEventListener("nagent:todo-updated", (ev) => {
  const detail = ev?.detail;
  if (!detail || !Array.isArray(detail.items)) return;
  items = detail.items;
  progress = detail.progress || "";
  render();
});

watch(
  () => store.chat.sessionId,
  (next) => onSessionChanged(next),
);

watch(
  () => (store.chat.messages || []).length,
  () => {
    if (sid && !items.length) void hydrate();
  },
);

window.addEventListener("app-shell-mounted", () => {
  onSessionChanged(store.chat.sessionId || null);
});