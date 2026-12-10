(function () {
  "use strict";

  const STORAGE_KEY = "nagent.mode";
  const VALID_MODES = new Set(["welcome", "transcript", "discussion", "tasks", "blueprints", "settings", "stories", "prs", "sandboxes"]);
  const DEFAULT_MODE = "welcome";

  let storiesEnabled = false;
  let prsEnabled = false;

  let sandboxesEnabled = false;

  const PAIRS = {
    welcome:    { btn: "mode-welcome-btn",    view: "view-welcome"    },
    transcript: { btn: "mode-transcript-btn", view: "view-transcript" },
    discussion: { btn: "mode-discussion-btn", view: "view-discussion" },
    tasks:      { btn: "mode-tasks-btn",      view: "view-tasks"      },
    blueprints: { btn: "mode-blueprints-btn", view: "view-blueprints" },
    settings:   { btn: "mode-settings-btn",   view: "view-settings"   },
    stories:    { btn: "mode-stories-btn",    view: "view-stories"    },
    prs:        { btn: "mode-prs-btn",        view: "view-prs"        },
    sandboxes:  { btn: "mode-sandboxes-btn",  view: "view-sandboxes"  },
  };

  const SECTION_DEFAULT = "privacy";
  const SECTION_STORAGE_KEY = "nagent.settings.section";
  const SIDEBAR_STORAGE_KEY = "nagent.sidebar.collapsed";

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
    } catch (_e) {   }
    return SECTION_DEFAULT;
  }

  function writeStoredSection(section) {
    try {
      localStorage.setItem(SECTION_STORAGE_KEY, section);
    } catch (_e) {   }
  }

  function syncHashFromDom() {
    const router = globalThis.__nagentRouter;
    if (router && router.pending && router.pending.mode) return;
    const mode = activeMode();
    let section = "";
    if (mode === "settings") {
      section = activeSettingsSection();
    } else if (mode === "discussion") {
      section = globalThis.__nagentChat?.currentSessionId?.() || "";
      if (!section) {
        const parts = (location.hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
        if (parts[0] === "discussion") section = parts[1] || "";
      }
    }
    const h = "#/" + mode + (section ? "/" + section : "");
    try {
      if (location.hash !== h) {
        history.replaceState(null, "", location.pathname + location.search + h);
      }
    } catch (_e) {   }
  }

  function show(mode, section, { dispatch = true } = {}) {
    const valid = VALID_MODES.has(mode);
    const m = valid ? mode : DEFAULT_MODE;
    if (valid) writeStoredMode(m);
    if (activeMode() !== m) applyMode(m, { dispatch });
    else syncHashFromDom();
    if (m === "settings") {
      const sec = section || readStoredSection();
      writeStoredSection(sec);
      applySettingsSection(sec, { dispatch });
    } else if (m === "discussion" && section) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-switch", { detail: { id: section } }),
      );
    }
  }

  function applySettingsSection(section, { dispatch = true } = {}) {
    const target = document.querySelector(
      `.settings-section[data-section-page="${section}"]`,
    ) ? section : SECTION_DEFAULT;

    const navHook = window.__nagentSettingsNav;
    if (navHook) {
      navHook.setActive(target);
    } else {
      for (const btn of document.querySelectorAll(".settings-nav-item")) {
        const isActive = btn.dataset.section === target;
        btn.setAttribute("aria-selected", String(isActive));
      }
    }
    for (const pane of document.querySelectorAll(".settings-section")) {
      pane.hidden = pane.dataset.sectionPage !== target;
    }
    if (dispatch) {
      document.dispatchEvent(
        new CustomEvent("settingssectionchange", {
          detail: { section: target },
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
      (mode !== "sandboxes" || sandboxesEnabled)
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
      const router = globalThis.__nagentRouter;
      if (router && router.go) router.go(mode, "");
      else {
        writeStoredMode(mode);
        applyMode(mode);
      }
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
        const router = globalThis.__nagentRouter;
        if (router && router.go) router.go("settings", section);
        else {
          writeStoredSection(section);
          applySettingsSection(section);
        }
      });
    }
  }

  function rebind() {
    wireModeButtons();
    applyMode(activeMode(), { dispatch: false });
    applySettingsSection(readStoredSection(), { dispatch: false });
    const storiesBtn = document.getElementById(PAIRS.stories.btn);
    if (storiesBtn) storiesBtn.hidden = !storiesEnabled;
    const prsBtn = document.getElementById(PAIRS.prs.btn);
    if (prsBtn) prsBtn.hidden = !prsEnabled;
    const sandboxesBtn = document.getElementById(PAIRS.sandboxes.btn);
    if (sandboxesBtn) sandboxesBtn.hidden = !sandboxesEnabled;
  }

  const initial = readStoredMode();
  applyMode(initial, { dispatch: false });
  applySettingsSection(readStoredSection(), { dispatch: false });
  applyStoredSidebarClass();
  wireModeButtons();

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

  globalThis.__nagentMode = {
    current: () => activeMode(),
    settingsSection: () => activeSettingsSection(),
    show,
    resyncHash: syncHashFromDom,
    showSettingsSection: (section) => {
      writeStoredSection(section);
      applySettingsSection(section);
    },
    setStoriesEnabled,
    storiesEnabled: () => storiesEnabled,
    setPrsEnabled,
    prsEnabled: () => prsEnabled,
    setSandboxesEnabled,
    sandboxesEnabled: () => sandboxesEnabled,
    rebind,
    sidebarCollapsed: readStoredSidebarCollapsed,
    SIDEBAR_STORAGE_KEY,
  };
})();
