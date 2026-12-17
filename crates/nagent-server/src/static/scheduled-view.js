import { computed, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, formatDateTime } from "/static/vue-support.js";
import { Markdown, PageHeader, StatusPill } from "/static/vue-components.js";
import { mode } from "/static/mode.js";
import { router } from "/static/router.js";
import { blueprintRun } from "/static/blueprint-run.js";

const DIGESTS_PATH = "/api/schedules/digests";
const SELECTED_KEY = "nagent.scheduled.task";
const LIST_OPEN_KEY = "nagent.sidebar.scheduledOpen";

const items = ref([]);
const selected = ref("");
const statusText = ref("");
const statusState = ref("");
let listOpen = readListOpen();

const current = computed(
  () => items.value.find((it) => it.task === selected.value) || null,
);

function readSelected() {
  try {
    return localStorage.getItem(SELECTED_KEY) || "";
  } catch (_e) {
    return "";
  }
}

function readListOpen() {
  try {
    return localStorage.getItem(LIST_OPEN_KEY) === "1";
  } catch (_e) {
    return false;
  }
}

function writeListOpen(value) {
  try {
    localStorage.setItem(LIST_OPEN_KEY, value ? "1" : "0");
  } catch (_e) {
  }
}

function writeSelected(value) {
  try {
    localStorage.setItem(SELECTED_KEY, value);
  } catch (_e) {
  }
}

function setStatus(message, state) {
  statusText.value = message || "";
  statusState.value = state || "";
}

function renderSidebar() {
  const wrap = document.getElementById("sidebar-scheduled");
  const ul = document.getElementById("scheduled-tasks");
  if (!wrap || !ul) return;
  ul.textContent = "";
  for (const it of items.value) {
    const li = document.createElement("li");
    const active = mode.current() === "scheduled" && it.task === selected.value;
    li.className = "chat-session-item" + (active ? " chat-session-item--active" : "");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "chat-session-title";
    btn.textContent = it.task;
    btn.title = it.task;
    btn.addEventListener("click", () => select(it.task));
    li.appendChild(btn);
    ul.appendChild(li);
  }
  wrap.hidden = items.value.length === 0 || !listOpen;
}

function select(task) {
  selected.value = task;
  writeSelected(task);
  renderSidebar();
  if (mode.current() !== "scheduled") router.go("scheduled", "");
}

async function refresh() {
  const api = useApi();
  setStatus("Loading…", "loading");
  try {
    const body = await api.get(DIGESTS_PATH);
    items.value = Array.isArray(body && body.data) ? body.data : [];
    mode.setScheduledEnabled(items.value.length > 0);
    const stored = readSelected();
    if (!items.value.some((it) => it.task === selected.value)) {
      selected.value = items.value.some((it) => it.task === stored)
        ? stored
        : items.value.length
          ? items.value[0].task
          : "";
      writeSelected(selected.value);
    }
    renderSidebar();
    setStatus("", "");
  } catch (err) {
    setStatus(`Could not load scheduled digests: ${err.message}`, "error");
  }
}

function openRun() {
  const it = current.value;
  if (it && it.run_id) blueprintRun.viewRun(it.blueprint, it.run_id);
}

function fmtDate(iso) {
  return formatDateTime(iso);
}

const ScheduledView = {
  components: { Markdown, PageHeader, StatusPill },
  setup() {
    return {
      items,
      selected,
      current,
      statusText,
      statusState,
      refresh,
      select,
      openRun,
      fmtDate,
    };
  },
};

function wireCaret() {
  const caret = document.getElementById("scheduled-caret");
  if (!caret || caret.__scheduledWired) return;
  caret.__scheduledWired = true;
  caret.classList.toggle("mode-caret--open", listOpen);
  caret.addEventListener("click", (ev) => {
    ev.stopPropagation();
    listOpen = !listOpen;
    writeListOpen(listOpen);
    caret.classList.toggle("mode-caret--open", listOpen);
    renderSidebar();
  });
}

function mountScheduledView() {
  wireCaret();
  mountApp("#view-scheduled", ScheduledView);
  void refresh();
}

window.addEventListener("app-shell-mounted", mountScheduledView);
document.addEventListener("modechange", (e) => {
  if (e.detail && e.detail.mode === "scheduled") void refresh();
  renderSidebar();
});
document.addEventListener("nagent:schedules-changed", () => void refresh());
document.addEventListener("nagent:schedule-report", () => void refresh());

mountScheduledView();
