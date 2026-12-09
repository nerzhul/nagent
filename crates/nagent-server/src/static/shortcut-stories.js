(function () {
  "use strict";

  const LIST_PATH = "/api/integrations/shortcut/stories";
  const INTEGRATION_PATH = "/api/integrations/shortcut";

  const els = {
    list: document.getElementById("stories-list"),
    overlay: document.getElementById("stories-overlay"),
    search: document.getElementById("stories-search"),
    includeDone: document.getElementById("stories-include-done"),
    refresh: document.getElementById("stories-refresh"),
  };

  let tabVisible = false;

  let currentQuery = "";

  const status = window.nagentUi.useStatus("stories-status", { mode: "data" });

  function setStatus(message, state) {
    status.set(message || "", state || "");
  }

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

  async function dashboardEnabled() {
    try {
      const svc = await apiFetch(INTEGRATION_PATH);
      if (!svc || svc.configured !== true) return false;
      const field = (svc.fields || []).find((f) => f.key === "show_dashboard");
      return !!field && field.value === "true";
    } catch (e) {
      return false;
    }
  }

  async function refreshTabVisibility() {
    const on = await dashboardEnabled();
    tabVisible = on;
    if (window.__nagentMode?.setStoriesEnabled) {
      window.__nagentMode.setStoriesEnabled(on);
    }
  }

  function renderList(data) {
    const stories = (data && data.stories) || [];
    if (window.__nagentStories) window.__nagentStories.setStories(stories);
  }

  let lastData = null; 
  let listInFlight = null; 
  let listAbort = null;
  let listGen = 0;

  function listKeyFor(query) {
    return `${query || ""}|${els.includeDone?.checked ? "done" : ""}`;
  }

  async function loadList(query) {
    if (!tabVisible || !els.list) return;
    const key = listKeyFor(query);
    if (listInFlight && listInFlight.key === key) return listInFlight.promise;
    if (listAbort) listAbort.abort();
    listAbort = new AbortController();
    const signal = listAbort.signal;
    const gen = ++listGen;
    currentQuery = query || "";
    const hadList = !!lastData;
    setStatus(hadList ? "Refreshing…" : "Loading…", "pending");
    if (!hadList && window.__nagentStories) {
      window.__nagentStories.setListState("loading");
    }
    const promise = (async () => {
      try {
        const q = new URLSearchParams();
        if (currentQuery) q.set("query", currentQuery);

        if (els.includeDone?.checked) q.set("include_done", "true");
        q.set("limit", "50");
        const body = await apiFetch(`${LIST_PATH}?${q.toString()}`, signal);
        if (gen !== listGen) return;
        lastData = body.data;
        renderList(body.data);
        document.dispatchEvent(new CustomEvent("nagent:badges-refresh"));
        const total = body.data && body.data.total;
        setStatus(
          typeof total === "number"
            ? `${body.data.count} of ${total} stories`
            : `${(body.data && body.data.count) || 0} stories`,
          "ok",
        );
      } catch (e) {
        if (gen !== listGen || signal.aborted) return;
        const msg = e.status === 401
          ? "Shortcut rejected the API token — reconnect the integration in Settings → Integrations."
          : `Failed to load stories: ${e.message}`;

        setStatus(msg, "error");
      }
    })();
    listInFlight = { key, promise };
    try {
      await promise;
    } finally {
      if (listInFlight && listInFlight.promise === promise) listInFlight = null;
    }
  }

  function closeOverlay() {
    if (els.overlay) els.overlay.hidden = true;
  }

  function openOverlay() {
    if (els.overlay) els.overlay.hidden = false;
  }

  function renderDetail(data) {
    if (window.__nagentStoryDetail) window.__nagentStoryDetail.setDetail(data);
  }

  async function openStory(id) {
    setStatus("Loading story…", "pending");
    try {
      const body = await apiFetch(`${LIST_PATH}/${encodeURIComponent(id)}`);
      renderDetail(body.data);
      openOverlay();
      setStatus("", "");
    } catch (e) {
      setStatus(`Failed to load story ${id}: ${e.message}`, "error");
    }
  }

  function init() {
    if (!els.list) return; 

    document.addEventListener("modechange", (e) => {
      if (e.detail && e.detail.mode === "stories" && tabVisible) {
        closeOverlay();
        loadList(currentQuery);
      }
    });

    document.addEventListener("integrationsupdated", () => {
      refreshTabVisibility();
    });

    if (els.refresh) {
      els.refresh.addEventListener("click", () => loadList(currentQuery));
    }
    if (els.overlay) {
      els.overlay.addEventListener("click", (e) => {
        if (e.target === els.overlay) closeOverlay();
      });
    }
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && els.overlay && !els.overlay.hidden) {
        closeOverlay();
      }
    });
    if (els.includeDone) {
      els.includeDone.addEventListener("change", () => loadList(currentQuery));
    }
    if (els.search) {
      let timer = null;
      els.search.addEventListener("input", () => {
        if (timer) clearTimeout(timer);
        timer = setTimeout(() => loadList(els.search.value.trim()), 400);
      });
      els.search.addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          if (timer) clearTimeout(timer);
          loadList(els.search.value.trim());
        }
      });
    }

    refreshTabVisibility();
  }

  if (!window.__nagentStoriesOpenWired) {
    window.__nagentStoriesOpenWired = true;
    document.addEventListener("nagent:stories-open", (e) => {
      const id = e.detail?.id;
      if (id != null) openStory(id);
    });

    document.addEventListener("nagent:stories-close", () => closeOverlay());
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
