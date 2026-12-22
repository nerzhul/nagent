import { router, onRoute, getPendingRoute, parseHash } from "/static/router.js";
import { chatRuntime } from "/static/store.js";

const STORAGE_KEY = "nagent.mode";
const VALID_MODES = new Set(["welcome", "transcript", "discussion", "tasks", "scheduled", "blueprints", "settings", "stories", "prs", "sandboxes", "reminders"]);
const DEFAULT_MODE = "welcome";

let storiesEnabled = false;
let prsEnabled = false;

let sandboxesEnabled = false;
let scheduledEnabled = false;
let remindersEnabled = false;

const PAIRS = {
  welcome:    { btn: "mode-welcome-btn",    view: "view-welcome"    },
  transcript: { btn: "mode-transcript-btn", view: "view-transcript" },
  discussion: { btn: "mode-discussion-btn", view: "view-discussion" },
  tasks:      { btn: "mode-tasks-btn",      view: "view-tasks"      },
  reminders:  { btn: "mode-reminders-btn",  view: "view-reminders"  },
  scheduled:  { btn: "mode-scheduled-btn",  view: "view-scheduled"  },
  blueprints: { btn: "mode-blueprints-btn", view: "view-blueprints" },
  settings:   { btn: "mode-settings-btn",   view: "view-settings"   },
  stories:    { btn: "mode-stories-btn",    view: "view-stories"    },
  prs:        { btn: "mode-prs-btn",        view: "view-prs"        },
  sandboxes:  { btn: "mode-sandboxes-btn",  view: "view-sandboxes"  },
};

const SECTION_DEFAULT = "privacy";
const SECTION_STORAGE_KEY = "nagent.settings.section";
const SUBTAB_STORAGE_KEY = "nagent.settings.subtab";
const SIDEBAR_STORAGE_KEY = "nagent.sidebar.collapsed";

let activeSubtab = "";
let lastDispatched = null;

function readStoredMode() {
  try {
    const v = localStorage.getItem(STORAGE_KEY);
    if (v && VALID_MODES.has(v)) return v;
  } catch (_e) {
  }
  return DEFAULT_MODE;
}

function writeStoredMode(mode) {
  try {
    localStorage.setItem(STORAGE_KEY, mode);
  } catch (_e) {
  }
}

function readStoredSection() {
  try {
    const v = localStorage.getItem(SECTION_STORAGE_KEY);
    if (v) return v;
  } catch (_e) {
  }
  return SECTION_DEFAULT;
}

function writeStoredSection(section) {
  try {
    localStorage.setItem(SECTION_STORAGE_KEY, section);
  } catch (_e) {
  }
}

function readStoredSubtab() {
  try {
    const v = localStorage.getItem(SUBTAB_STORAGE_KEY);
    if (v) return v;
  } catch (_e) {
  }
  return "";
}

function writeStoredSubtab(subtab) {
  try {
    localStorage.setItem(SUBTAB_STORAGE_KEY, subtab || "");
  } catch (_e) {
  }
}

function syncHashFromDom() {
  if (getPendingRoute().mode) return;
  const mode = activeMode();
  let section = "";
  let subtab = "";
  if (mode === "settings") {
    section = activeSettingsSection();
    subtab = activeSubtab;
  } else if (mode === "discussion") {
    const dep = chatRuntime.deps.activeSessionId;
    section = (dep ? dep() : chatRuntime.currentSessionId) || "";
    if (!section) {
      const parts = (location.hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
      if (parts[0] === "discussion") section = parts[1] || "";
    }
  }
  const h =
    "#/" + mode +
    (section ? "/" + section : "") +
    (mode === "settings" && subtab ? "/" + subtab : "");
  try {
    if (location.hash !== h) {
      history.replaceState(null, "", location.pathname + location.search + h);
    }
  } catch (_e) {
  }
}

function show(mode, section, { dispatch = true, subtab = "" } = {}) {
  const valid = VALID_MODES.has(mode);
  const m = valid ? mode : DEFAULT_MODE;
  if (valid) writeStoredMode(m);
  if (activeMode() !== m) applyMode(m, { dispatch });
  else syncHashFromDom();
  if (m === "settings") {
    const sec = section || readStoredSection();
    writeStoredSection(sec);
    writeStoredSubtab(subtab);
    applySettingsSection(sec, { dispatch, subtab });
  } else if (m === "discussion" && section) {
    document.dispatchEvent(
      new CustomEvent("nagent:session-switch", { detail: { id: section } }),
    );
  }
}

function applySettingsSection(section, { dispatch = true, subtab = "" } = {}) {
  activeSubtab = subtab || "";
  const target = document.querySelector(
    `.settings-section[data-section-page="${section}"]`,
  ) ? section : SECTION_DEFAULT;

  for (const pane of document.querySelectorAll(".settings-section")) {
    pane.hidden = pane.dataset.sectionPage !== target;
  }
  if (dispatch) {
    document.dispatchEvent(
      new CustomEvent("settingssectionchange", {
        detail: { section: target, subtab: activeSubtab },
      }),
    );
  }
  if (activeMode() === "settings") syncHashFromDom();
}

function activeSettingsSection() {
  const btn = document.querySelector(
    '.settings-nav-item[aria-selected="true"]',
  );
  return btn ? btn.dataset.section : SECTION_DEFAULT;
}

function applyMode(mode, { dispatch = true } = {}) {
  const active =
    VALID_MODES.has(mode) &&
    (mode !== "stories" || storiesEnabled) &&
    (mode !== "prs" || prsEnabled) &&
    (mode !== "sandboxes" || sandboxesEnabled) &&
    (mode !== "scheduled" || scheduledEnabled) &&
    (mode !== "reminders" || remindersEnabled)
      ? mode
      : DEFAULT_MODE;
  for (const [m, pair] of Object.entries(PAIRS)) {
    const btn = document.getElementById(pair.btn);
    const view = document.getElementById(pair.view);
    const isActive = m === active;
    if (view) view.hidden = !isActive;
    if (view) view.dataset.active = String(isActive);
    if (btn) btn.setAttribute("aria-selected", String(isActive));
  }
  if (dispatch) {
    document.dispatchEvent(
      new CustomEvent("modechange", { detail: { mode: active } }),
    );
  }
  syncHashFromDom();
}

function onClick(mode) {
  return () => {
    const current = activeMode();
    if (mode === current) return;
    router.go(mode, "");
  };
}

function activeMode() {
  for (const [m, pair] of Object.entries(PAIRS)) {
    const view = document.getElementById(pair.view);
    if (view && view.dataset.active === "true") return m;
  }
  return DEFAULT_MODE;
}

function readStoredSidebarCollapsed() {
  try {
    return localStorage.getItem(SIDEBAR_STORAGE_KEY) === "1";
  } catch (_e) {
    return false;
  }
}

function applyStoredSidebarClass() {
  const sb = document.getElementById("app-sidebar");
  if (sb) sb.classList.toggle("sidebar-collapsed", readStoredSidebarCollapsed());
}

function wireModeButtons() {
  for (const [mode, pair] of Object.entries(PAIRS)) {
    const btn = document.getElementById(pair.btn);
    if (!btn || btn.__modeWired) continue;
    btn.__modeWired = true;
    btn.addEventListener("click", onClick(mode));
  }

  for (const btn of document.querySelectorAll(".settings-nav-item")) {
    const section = btn.dataset.section;
    if (!section || btn.__sectionWired) continue;
    btn.__sectionWired = true;
    btn.addEventListener("click", () => {
      router.go("settings", section);
    });
  }
}

function rebind() {
  wireModeButtons();
  if (lastDispatched) {
    applyMode(lastDispatched.mode, { dispatch: false });
    applySettingsSection(lastDispatched.section || readStoredSection(), {
      dispatch: false,
      subtab: lastDispatched.subtab || "",
    });
  } else {
    applyMode(activeMode(), { dispatch: false });
    applySettingsSection(readStoredSection(), {
      dispatch: false,
      subtab: readStoredSubtab(),
    });
  }
  const storiesBtn = document.getElementById(PAIRS.stories.btn);
  if (storiesBtn) storiesBtn.hidden = !storiesEnabled;
  const prsBtn = document.getElementById(PAIRS.prs.btn);
  if (prsBtn) prsBtn.hidden = !prsEnabled;
  const sandboxesBtn = document.getElementById(PAIRS.sandboxes.btn);
  if (sandboxesBtn) sandboxesBtn.hidden = !sandboxesEnabled;
  const scheduledBtn = document.getElementById(PAIRS.scheduled.btn);
  if (scheduledBtn) scheduledBtn.hidden = !scheduledEnabled;
  const remindersBtn = document.getElementById(PAIRS.reminders.btn);
  if (remindersBtn) remindersBtn.hidden = !remindersEnabled;
}

function boot() {
  if (lastDispatched) {
    show(lastDispatched.mode, lastDispatched.section, {
      dispatch: lastDispatched.mode === "settings",
      subtab: lastDispatched.subtab || "",
    });
  } else {
    applyMode(readStoredMode(), { dispatch: false });
    applySettingsSection(readStoredSection(), {
      dispatch: false,
      subtab: readStoredSubtab(),
    });
  }
  applyStoredSidebarClass();
  wireModeButtons();
}

function showSettingsSection(section) {
  writeStoredSection(section);
  writeStoredSubtab("");
  applySettingsSection(section, { subtab: "" });
}

function showSettingsSubtab(subtab) {
  activeSubtab = subtab || "";
  writeStoredSubtab(activeSubtab);
  if (activeMode() !== "settings") return;
  const route = parseHash();
  if (route.mode !== "settings" || !route.section) return;
  const h = "#/settings/" + route.section + (activeSubtab ? "/" + activeSubtab : "");
  try {
    if (location.hash !== h) {
      history.replaceState(null, "", location.pathname + location.search + h);
    }
  } catch (_e) {
  }
}

onRoute((p, dispatch) => {
  if (p.mode || dispatch) {
    lastDispatched = p.mode ? p : null;
    show(p.mode, p.section, { dispatch: !!dispatch, subtab: p.subtab || "" });
  } else {
    lastDispatched = null;
    syncHashFromDom();
  }
});

document.addEventListener("nagent:settings-nav-mounted", () => {
  rebind();
});
document.addEventListener("nagent:settings-section-request", (e) => {
  const section = e.detail && e.detail.section;
  if (section) showSettingsSection(section);
});

boot();

window.addEventListener("app-shell-mounted", boot);

function setStoriesEnabled(on) {
  storiesEnabled = on;
  const btn = document.getElementById(PAIRS.stories.btn);
  if (btn) btn.hidden = !on;
  const stored = readStoredMode();
  if (on && stored === "stories") {
    applyMode("stories");
  } else if (!on && activeMode() === "stories") {
    writeStoredMode(DEFAULT_MODE);
    applyMode(DEFAULT_MODE);
  }
  document.dispatchEvent(
    new CustomEvent("dashboardflags", {
      detail: { stories: storiesEnabled, prs: prsEnabled },
    }),
  );
}

function setPrsEnabled(on) {
  prsEnabled = on;
  const btn = document.getElementById(PAIRS.prs.btn);
  if (btn) btn.hidden = !on;
  const stored = readStoredMode();
  if (on && stored === "prs") {
    applyMode("prs");
  } else if (!on && activeMode() === "prs") {
    writeStoredMode(DEFAULT_MODE);
    applyMode(DEFAULT_MODE);
  }
  document.dispatchEvent(
    new CustomEvent("dashboardflags", {
      detail: { stories: storiesEnabled, prs: prsEnabled },
    }),
  );
}

function setSandboxesEnabled(on) {
  sandboxesEnabled = on;
  const btn = document.getElementById(PAIRS.sandboxes.btn);
  if (btn) btn.hidden = !on;
  const stored = readStoredMode();
  if (on && stored === "sandboxes") {
    applyMode("sandboxes");
  } else if (!on && activeMode() === "sandboxes") {
    writeStoredMode(DEFAULT_MODE);
    applyMode(DEFAULT_MODE);
  }
  document.dispatchEvent(
    new CustomEvent("dashboardflags", {
      detail: { stories: storiesEnabled, prs: prsEnabled, sandboxes: sandboxesEnabled },
    }),
  );
}

function setScheduledEnabled(on) {
  scheduledEnabled = on;
  const btn = document.getElementById(PAIRS.scheduled.btn);
  if (btn) btn.hidden = !on;
  const stored = readStoredMode();
  if (on && stored === "scheduled") {
    applyMode("scheduled");
  } else if (!on && activeMode() === "scheduled") {
    writeStoredMode(DEFAULT_MODE);
    applyMode(DEFAULT_MODE);
  }
}

function setRemindersEnabled(on) {
  remindersEnabled = on;
  const btn = document.getElementById(PAIRS.reminders.btn);
  if (btn) btn.hidden = !on;
  const stored = readStoredMode();
  if (on && stored === "reminders") {
    applyMode("reminders");
  } else if (!on && activeMode() === "reminders") {
    writeStoredMode(DEFAULT_MODE);
    applyMode(DEFAULT_MODE);
  }
}

export const mode = {
  current: () => activeMode(),
  settingsSection: () => activeSettingsSection(),
  settingsSubtab: () => activeSubtab,
  show,
  resyncHash: syncHashFromDom,
  showSettingsSection,
  showSettingsSubtab,
  setStoriesEnabled,
  storiesEnabled: () => storiesEnabled,
  setPrsEnabled,
  prsEnabled: () => prsEnabled,
  setSandboxesEnabled,
  sandboxesEnabled: () => sandboxesEnabled,
  setScheduledEnabled,
  scheduledEnabled: () => scheduledEnabled,
  setRemindersEnabled,
  remindersEnabled: () => remindersEnabled,
  rebind,
  sidebarCollapsed: readStoredSidebarCollapsed,
  SIDEBAR_STORAGE_KEY,
};
