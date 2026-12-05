(function () {
  "use strict";

  const PRS_PATH = "/api/integrations/github/prs";
  const STORIES_PATH = "/api/integrations/shortcut/stories";
  const FETCH_TIMEOUT_MS = 20_000;

  async function apiFetch(path, signal) {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), FETCH_TIMEOUT_MS);
    const onAbort = () => ctrl.abort();
    if (signal) {
      if (signal.aborted) ctrl.abort();
      else signal.addEventListener("abort", onAbort, { once: true });
    }
    try {
      const resp = await fetch(path, { credentials: "same-origin", signal: ctrl.signal });
      if (!resp.ok) {
        let msg = `HTTP ${resp.status}`;
        try {
          const body = await resp.json();
          if (body && typeof body.error === "string") msg = body.error;
        } catch {
          /* keep the status */
        }
        const err = new Error(msg);
        err.status = resp.status;
        throw err;
      }
      if (resp.status === 204) return null;
      const text = await resp.text();
      return text ? JSON.parse(text) : null;
    } finally {
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onAbort);
    }
  }

  let loadCtrl = null;

  function widgetDefs() {
    const mode = globalThis.__nagentMode;
    return [
      { id: "prs", enabled: () => !!mode?.prsEnabled?.() },
      { id: "stories", enabled: () => !!mode?.storiesEnabled?.() },
    ];
  }

  async function loadWidget(w) {
    const hook = globalThis.__nagentWelcome;
    if (!hook) return;
    if (!w.enabled()) {
      hook.setWidget(w.id, { state: "disabled", countText: "—", hint: "Connect in Settings" });
      return;
    }
    hook.setWidget(w.id, { state: "loading", countText: "…", hint: "" });
    try {
      let count;
      if (w.id === "prs") {
        const body = await apiFetch(`${PRS_PATH}?state=open&limit=1`, loadCtrl?.signal);
        const d = body?.data ?? body;
        count = d && typeof d.total === "number" ? d.total : (d?.count ?? 0);
      } else {
        const body = await apiFetch(`${STORIES_PATH}?limit=1`, loadCtrl?.signal);
        const d = body?.data ?? body;
        count = d && typeof d.total === "number" ? d.total : (d?.count ?? 0);
      }
      hook.setWidget(w.id, {
        state: count > 0 ? "ok" : "zero",
        count,
        countText: String(count),
        hint: count > 0 ? "Open" : "Nothing open",
      });
    } catch (e) {
      if (e?.name === "AbortError") return;
      hook.setWidget(w.id, {
        state: "error",
        countText: "!",
        hint: e?.status === 401 || e?.status === 403 ? "Sign in" : "Unavailable",
      });
    }
  }

  function loadAll() {
    if (loadCtrl) loadCtrl.abort();
    loadCtrl = new AbortController();
    for (const w of widgetDefs()) loadWidget(w);
  }

  function activeIsWelcome() {
    return globalThis.__nagentMode?.current?.() === "welcome";
  }

  function init() {
    if (!document.getElementById("view-welcome")) return;
    if (activeIsWelcome()) loadAll();
  }

  if (!globalThis.__nagentWelcomeWired) {
    globalThis.__nagentWelcomeWired = true;
    document.addEventListener("modechange", (e) => {
      if (e?.detail?.mode === "welcome") loadAll();
    });
    document.addEventListener("integrationsupdated", () => {
      if (activeIsWelcome()) loadAll();
    });
    document.addEventListener("dashboardflags", () => {
      if (activeIsWelcome()) loadAll();
    });
    document.addEventListener("nagent:welcome-view-ready", () => {
      if (activeIsWelcome()) loadAll();
    });
    globalThis.addEventListener("app-shell-mounted", init);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
