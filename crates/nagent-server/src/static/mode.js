// nagent — mode toggle (Welcome / Transcript / Discussion / Tasks / Settings / Stories / PRs).
//
// Eight views, only one visible at a time. The active mode is
// persisted in `localStorage` so a reload lands the user where
// they left off, and mirrored into `location.hash` (`#/mode`,
// `#/settings/<section>`) by `router.js` so every view has a
// shareable URL. `applyMode` flips the DOM nodes by-id from the
// PAIRS table without any per-mode branching.
//
// The Stories and PRs views are special: their tabs only exist
// when the matching integration has its `show_dashboard`
// checkbox ticked (shortcut-stories.js calls `setStoriesEnabled`,
// github-prs.js calls `setPrsEnabled`). A persisted "stories" /
// "prs" mode with the tab hidden falls back to the default mode
// instead of stranding the user on an empty view.
//
// The Settings view itself is a 2-column shell (llama.cpp style)
// with a left rail of section tabs and a right pane that shows one
// section at a time. `applySettingsSection` owns that sub-nav;
// the active section is persisted in `localStorage` so leaving
// and re-entering the Settings tab lands the user on the same
// section.
//
// `modechange` is dispatched on `document` whenever the active
// mode flips; `chat.js` listens for it to lazy-load the model
// list / hydrate history on first entry to Discussion mode.

(function () {
  "use strict";

  const STORAGE_KEY = "nagent.mode";
  const VALID_MODES = new Set(["welcome", "transcript", "discussion", "tasks", "blueprints", "settings", "stories", "prs", "sandboxes"]);
  const DEFAULT_MODE = "welcome";
  // Whether the Stories / PRs tabs are currently available (driven
  // by the integrations' `show_dashboard` checkboxes — see
  // shortcut-stories.js / github-prs.js). Read by `applyMode` so a
  // persisted "stories" / "prs" mode cannot select a hidden view.
  let storiesEnabled = false;
  let prsEnabled = false;
  // Whether the Sandboxes tab is available (driven by the
  // `/api/features` `sandboxes` flag — the server-side
  // `[sandboxes].enabled`). Same hidden-tab rules as stories/prs.
  let sandboxesEnabled = false;

  // Tab-button ↔ view-id mapping. Kept as a single object so the
  // list of modes is the only source of truth — `applyMode` walks
  // it and flips `hidden` / `aria-selected` per pair.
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

  // Settings sub-navigation: rail-button ↔ pane-page mapping. Mirrors
  // `data-section` on `.settings-nav-item` and `data-section-page`
  // on `.settings-section` in `index.html`. Section change is a
  // pure DOM toggle (one `aria-selected="true"`, one pane unhidden)
  // — no `<details>` collapses or scroll bookkeeping involved.
  const SECTION_DEFAULT = "privacy";
  const SECTION_STORAGE_KEY = "nagent.settings.section";
  const SIDEBAR_STORAGE_KEY = "nagent.sidebar.collapsed";

  function readStoredMode() {
    try {
      const v = localStorage.getItem(STORAGE_KEY);
      if (v && VALID_MODES.has(v)) return v;
    } catch (_e) {
      // localStorage can throw in private mode / file:// origins; fall
      // back to the default rather than failing the whole UI.
    }
    return DEFAULT_MODE;
  }

  function writeStoredMode(mode) {
    try {
      localStorage.setItem(STORAGE_KEY, mode);
    } catch (_e) {
      // Same as above: ignore quota / availability errors. The in-page
      // toggle still works, only persistence is lost.
    }
  }

  function readStoredSection() {
    try {
      const v = localStorage.getItem(SECTION_STORAGE_KEY);
      if (v) return v;
    } catch (_e) { /* same fallback rationale as readStoredMode */ }
    return SECTION_DEFAULT;
  }

  function writeStoredSection(section) {
    try {
      localStorage.setItem(SECTION_STORAGE_KEY, section);
    } catch (_e) { /* same fallback rationale as writeStoredMode */ }
  }

  // Mirror the active mode / settings section into `location.hash`
  // via replaceState (which does NOT fire `hashchange`, so there is
  // no loop with router.js). Skipped while router.js still holds a
  // pending deep link to apply — otherwise the boot-time applyMode
  // would clobber `#/prs` with the stored mode before router.js runs.
  function syncHashFromDom() {
    const router = globalThis.__nagentRouter;
    if (router && router.pending && router.pending.mode) return;
    const mode = activeMode();
    const section = mode === "settings" ? activeSettingsSection() : "";
    const h = "#/" + mode + (section ? "/" + section : "");
    try {
      if (location.hash !== h) {
        history.replaceState(null, "", location.pathname + location.search + h);
      }
    } catch (_e) { /* sandboxed iframe: URL stays stale, navigation still works */ }
  }

  // Single entry point used by router.js (hashchange / deep link) and
  // by the `__nagentRouter.go` fallback: validate the mode, persist
  // it, apply it, and apply the settings section when relevant.
  // `applyMode` / `applySettingsSection` take care of the hash sync.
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
    }
  }

  // Show the requested section in the right pane and mark the
  // matching rail button as selected. Unknown section ids fall back
  // to `SECTION_DEFAULT` so a stale localStorage value from an older
  // build cannot strand the user on an empty pane.
  function applySettingsSection(section, { dispatch = true } = {}) {
    const target = document.querySelector(
      `.settings-section[data-section-page="${section}"]`,
    ) ? section : SECTION_DEFAULT;

    // When the settings rail is a Vue mount (settings-nav-view.js),
    // aria-selected is a template binding — push the state through
    // the hook so a re-patch does not overwrite it imperatively.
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
    // A "stories" / "prs" mode requested while its tab is hidden
    // (dashboard checkbox off) falls back to the default mode — the
    // view would be empty otherwise.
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

  // Compute the currently-active mode by walking `PAIRS` and finding
  // the view whose `dataset.active === "true"`. Replaces the old
  // two-way ternary now that there are three modes.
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

  // Apply the persisted sidebar width *synchronously* at clone time
  // (this classic script runs before the first paint) so a stored
  // "collapsed" state does not flash the expanded sidebar.
  function applyStoredSidebarClass() {
    const sb = document.getElementById("app-sidebar");
    if (sb) sb.classList.toggle("sidebar-collapsed", readStoredSidebarCollapsed());
  }

  // The rebind guards are expando properties (NOT data-* attributes):
  // a data-* attribute would be serialized into the sidebar's innerHTML
  // and reappear on the nodes Vue recreates when app-sidebar.js mounts,
  // which would make rebind() skip exactly the fresh buttons it must
  // wire. An expando survives only on the live element it was set on.
  function wireModeButtons() {
    for (const [mode, pair] of Object.entries(PAIRS)) {
      const btn = document.getElementById(pair.btn);
      if (!btn || btn.__modeWired) continue;
      btn.__modeWired = true;
      btn.addEventListener("click", onClick(mode));
    }

    // Settings sub-nav: clicking a rail button persists the new
    // section and dispatches `settingssectionchange` for any
    // subscriber that wants to react (e.g. re-hydrating the
    // Integrations list once it becomes visible).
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

  // `app-sidebar.js` mounts a Vue app on `#app-sidebar`, which
  // replaces the sidebar's children — including the mode buttons
  // wired above. `rebind` re-attaches the listeners (guarded per
  // button) and restores the persisted selection state on the fresh
  // nodes.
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

  // Re-hydrate the active view from localStorage *before* wiring the
  // listeners so the first paint already reflects the persisted mode
  // (no flash of the wrong tab being selected).
  const initial = readStoredMode();
  applyMode(initial, { dispatch: false });
  applySettingsSection(readStoredSection(), { dispatch: false });
  applyStoredSidebarClass();
  wireModeButtons();

  // Show / hide the Stories tab (called by shortcut-stories.js once
  // it has read the Shortcut integration's `show_dashboard` flag).
  // Re-applies the persisted mode when it flips so a user who left
  // the app on the Stories tab lands back there when the tab
  // becomes available (and is moved off it when the tab disappears).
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

  // Same as `setStoriesEnabled` but for the GitHub "PRs" tab (called
  // by github-prs.js once it has read the GitHub integration's
  // `show_dashboard` flag).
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

  // Same as `setPrsEnabled` but for the "Sandboxes" tab, driven by the
  // `/api/features` `sandboxes` flag (plan 1796759253278 — called by
  // sandboxes-view.js after the features fetch).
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

  // Export a tiny read-only handle for chat.js to detect re-entries
  // (the `modechange` event already covers this, but the helper is
  // useful in tests / debugging).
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
