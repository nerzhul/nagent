(function () {
  "use strict";

  const PRS_PATH = "/api/integrations/github/prs";
  const STORIES_PATH = "/api/integrations/shortcut/stories";
  const RUNS_PATH = "/api/tasks/runs?limit=5";
  const AGENTS_PATH = "/v1/agents";
  const SUGGESTION_LIMIT = 6;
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
      return await window.nagentApi.get(path, { signal: ctrl.signal });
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
    loadHome();
  }

  function el(tag, className, text) {
    const e = document.createElement(tag);
    if (className) e.className = className;
    if (text != null) e.textContent = text;
    return e;
  }

  function section(titleText) {
    const sec = el("section", "welcome-section");
    sec.appendChild(el("h3", "welcome-section-title", titleText));
    return sec;
  }

  function fmtTime(iso) {
    const f = window.nagentUi?.formatDateTime;
    return typeof f === "function" ? f(iso) : (iso || "");
  }

  function renderQuickActions(container) {
    const sec = section("Quick actions");
    const row = el("div", "welcome-actions");
    const mk = (label, fn) => {
      const b = el("button", "ghost welcome-action", label);
      b.type = "button";
      b.addEventListener("click", fn);
      return b;
    };
    row.appendChild(mk("New chat", () => {
      document.getElementById("chat-new-session")?.click();
    }));
    row.appendChild(mk("New task", () => {
      globalThis.__nagentRouter?.go?.("tasks", "");
      requestAnimationFrame(() => document.getElementById("tasks-new")?.click());
    }));
    row.appendChild(mk("Open sandboxes", () => {
      globalThis.__nagentRouter?.go?.("sandboxes", "");
    }));
    sec.appendChild(row);
    container.appendChild(sec);
  }

  function renderRecentSessions(container) {
    const sec = section("Recent chats");
    container.appendChild(sec);
    const list = el("ul", "welcome-list");
    sec.appendChild(list);
    let sessions = window.__nagentSessionListSnapshot?.sessions;
    if (!Array.isArray(sessions)) sessions = [];
    const top = [...sessions]
      .sort((a, b) => (b.updatedAt || b.createdAt || 0) - (a.updatedAt || a.createdAt || 0))
      .slice(0, 5);
    if (!top.length) {
      list.appendChild(el("li", "welcome-empty", "No chats yet."));
      return;
    }
    for (const s of top) {
      const li = el("li", "welcome-item");
      const btn = el("button", "welcome-item-btn");
      btn.type = "button";
      btn.appendChild(el("span", "welcome-item-title", s.title || "New chat"));
      const ts = s.updatedAt || s.createdAt || 0;
      btn.appendChild(el("span", "welcome-item-meta", ts ? fmtTime(new Date(ts).toISOString()) : ""));
      btn.addEventListener("click", () => {
        document.dispatchEvent(new CustomEvent("nagent:session-switch", { detail: { id: s.id } }));
      });
      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  async function renderRecentRuns(container, signal) {
    const sec = section("Recent runs");
    container.appendChild(sec);
    const list = el("ul", "welcome-list");
    sec.appendChild(list);
    let runs;
    try {
      const body = await apiFetch(RUNS_PATH, signal);
      runs = (body && body.data) || [];
    } catch (e) {
      if (e?.name === "AbortError") return;
      list.appendChild(el("li", "welcome-empty", "Runs unavailable."));
      return;
    }
    if (!runs.length) {
      list.appendChild(el("li", "welcome-empty", "No runs yet."));
      return;
    }
    for (const r of runs) {
      const li = el("li", "welcome-item");
      const btn = el("button", "welcome-item-btn");
      btn.type = "button";
      btn.appendChild(el("span", "welcome-item-title", r.task ? `/${r.task}` : (r.blueprint || "run")));
      const pill = el("span", "status-pill", r.status || "");
      pill.dataset.state = r.status === "ok" ? "ok" : r.status === "running" ? "warn" : "error";
      btn.appendChild(pill);
      btn.appendChild(el("span", "welcome-item-meta", fmtTime(r.started_at)));
      btn.addEventListener("click", () => {
        globalThis.__nagentRouter?.go?.("blueprints", "");
        window.__nagentBlueprintRun?.viewRun?.(r.blueprint, r.id);
      });
      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  async function renderSuggestions(container, signal) {
    const sec = section("Try an agent");
    container.appendChild(sec);
    const row = el("div", "welcome-suggestions");
    sec.appendChild(row);
    let agents;
    try {
      const body = await apiFetch(AGENTS_PATH, signal);
      agents = ((body && body.data) || [])
        .filter((a) => a && a.name && a.description)
        .sort((a, b) => String(a.name).localeCompare(String(b.name)))
        .slice(0, SUGGESTION_LIMIT);
    } catch (e) {
      if (e?.name === "AbortError") return;
      row.appendChild(el("p", "welcome-empty", "Suggestions unavailable."));
      return;
    }
    if (!agents.length) {
      row.appendChild(el("p", "welcome-empty", "No agents available."));
      return;
    }
    for (const a of agents) {
      const b = el("button", "welcome-suggestion");
      b.type = "button";
      b.title = a.description;
      b.appendChild(el("code", "welcome-suggestion-name", `/${a.name}`));
      b.appendChild(el("span", "welcome-suggestion-desc", a.description));
      b.addEventListener("click", () => {
        globalThis.__nagentRouter?.go?.("discussion", "");
        window.__nagentChat?.prefill?.(`/${a.name} `);
      });
      row.appendChild(b);
    }
  }

  function loadHome() {
    const host = document.getElementById("welcome-sections");
    if (!host) return;
    host.textContent = "";
    renderQuickActions(host);
    renderRecentSessions(host);
    void renderRecentRuns(host, loadCtrl?.signal);
    void renderSuggestions(host, loadCtrl?.signal);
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
    document.addEventListener("nagent:chat-sessions-refreshed", () => {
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
