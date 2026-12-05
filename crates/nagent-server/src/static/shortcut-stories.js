// nagent — Shortcut "Stories" dashboard tab.
//
// Shows the top-menu "Stories" tab only when the Shortcut
// integration has the "Show my stories dashboard" checkbox ticked
// (GET /api/integrations/shortcut → field `show_dashboard`). The
// list and the detail come from the pure-API endpoints
//   GET /api/integrations/shortcut/stories?query=&limit=
//   GET /api/integrations/shortcut/stories/:id
// which read the caller's vault token server-side — the LLM is
// never involved in this view.
//
// Classic deferred script (like mode.js): marked / DOMPurify are
// UMD globals loaded in <head>, and the mode toggle is exposed as
// `window.__nagentMode`.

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

  // True when the tab is visible; drives whether we fetch at all.
  let tabVisible = false;
  // The query the currently-rendered list was loaded with, so the
  // Refresh button re-runs the same search.
  let currentQuery = "";

  // One shared status composable (re-queries #stories-status by id on
  // every write, so it survives shell re-clones).
  const status = window.nagentUi.useStatus("stories-status", { mode: "data" });

  function setStatus(message, state) {
    status.set(message || "", state || "");
  }

  // Network guard for every dashboard call: a 20 s timeout plus an
  // optional caller AbortSignal (superseded loads are cancelled), so
  // a hung upstream can never wedge the view. The fetch mechanics come
  // from the shared window.nagentApi (vue-support.js).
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

  // --- Tab visibility -----------------------------------------------------

  async function dashboardEnabled() {
    try {
      const svc = await apiFetch(INTEGRATION_PATH);
      if (!svc || svc.configured !== true) return false;
      const field = (svc.fields || []).find((f) => f.key === "show_dashboard");
      return !!field && field.value === "true";
    } catch (e) {
      // Not logged in / server without the shortcut-api feature:
      // the tab simply stays hidden.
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

  // --- List ---------------------------------------------------------------

  // The list itself is rendered by the Vue mount (stories-view.js);
  // this module only feeds it data.
  function renderList(data) {
    const stories = (data && data.stories) || [];
    if (window.__nagentStories) window.__nagentStories.setStories(stories);
  }

  // SWR + single-flight: a reload (tab re-entry, search keystroke,
  // Refresh) never blanks the list — the last good result stays on
  // screen under a "Refreshing…" note while the new one loads. One
  // in-flight request per query key; a newer load aborts the older
  // one, and a generation counter stops a stale response from
  // rendering over a newer one.
  let lastData = null; // last successful list payload
  let listInFlight = null; // { key, promise }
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
        // The server always ANDs `owner:<me>` onto the query, so the
        // free-text filter can only ever match the user's own stories.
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
        // Keep the previous list on screen on failure; only the
        // status line reports the error.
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

  // --- Detail (overlay) ---------------------------------------------------

  // The story detail opens as a modal overlay on top of the list —
  // closed by the × button, by clicking the backdrop, or with Esc.
  function closeOverlay() {
    if (els.overlay) els.overlay.hidden = true;
  }

  function openOverlay() {
    if (els.overlay) els.overlay.hidden = false;
  }

  // The detail card is rendered by the Vue mount (stories-detail-view.js);
  // markdown bodies only reach the DOM through the sanitized Markdown
  // component (DOMPurify) on that side.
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

  // --- Wiring -------------------------------------------------------------

  function init() {
    if (!els.list) return; // view markup missing — nothing to do

    document.addEventListener("modechange", (e) => {
      if (e.detail && e.detail.mode === "stories" && tabVisible) {
        closeOverlay();
        loadList(currentQuery);
      }
    });

    // Re-evaluate tab visibility whenever an integration is saved or
    // removed in the Settings view.
    document.addEventListener("integrationsupdated", () => {
      refreshTabVisibility();
    });

    if (els.refresh) {
      els.refresh.addEventListener("click", () => loadList(currentQuery));
    }
    if (els.overlay) {
      // Click on the backdrop (not on the card) closes the overlay.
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

  // List rows rendered by the Vue mount (stories-view.js) dispatch
  // this document-level event; guarded by a window expando because
  // `document` survives shell re-clones and must not be bound twice.
  if (!window.__nagentStoriesOpenWired) {
    window.__nagentStoriesOpenWired = true;
    document.addEventListener("nagent:stories-open", (e) => {
      const id = e.detail?.id;
      if (id != null) openStory(id);
    });
    // The close button lives inside the Vue mount (stories-detail-view.js),
    // so it reaches us through a document event.
    document.addEventListener("nagent:stories-close", () => closeOverlay());
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
