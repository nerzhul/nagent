import { storiesView } from "/static/stories-view.js";
// Benign import cycle: stories-detail-view.js imports `storiesNav` from
// this module while this module imports `storyDetail` from it. This module
// always finishes evaluating before stories-detail-view.js's body runs
// (dependency order), and every cross-module call happens after evaluation
// anyway (event handlers, computed getters).
import { storyDetail } from "/static/stories-detail-view.js";
import { mode } from "/static/mode.js";
import { chat } from "/static/chat.js";

export const storiesNav = (function () {
  "use strict";

  const LIST_PATH = "/api/integrations/shortcut/stories";
  const INTEGRATION_PATH = "/api/integrations/shortcut";
  const FILTERS_LS_KEY = "nagent.stories.filters";

  // The stories UI lives in the app-shell template until auth.js probes
  // /api/me and clones it, so these elements do not exist at module
  // evaluation time; collectEls() re-resolves them on every init pass.
  const els = {};

  function collectEls() {
    els.list = document.getElementById("stories-list");
    els.overlay = document.getElementById("stories-overlay");
    els.search = document.getElementById("stories-search");
    els.type = document.getElementById("stories-type");
    els.label = document.getElementById("stories-label");
    els.sort = document.getElementById("stories-sort");
    els.group = document.getElementById("stories-group");
    els.includeDone = document.getElementById("stories-include-done");
    els.refresh = document.getElementById("stories-refresh");
    els.reset = document.getElementById("stories-reset-filters");
    els.bulkChat = document.getElementById("stories-bulk-chat");
    els.bulkCopy = document.getElementById("stories-bulk-copy");
    els.selectionBar = document.getElementById("stories-selection-bar");
    els.selectionCount = document.getElementById("stories-selection-count");
  }

  let tabVisible = false;

  let currentQuery = "";
  let filterType = "";
  let filterLabel = "";
  let sortMode = "updated_desc";
  let groupMode = "";

  const selectedIds = new Set();

  const status = window.nagentUi.useStatus("stories-status", { mode: "data" });

  function setStatus(message, state) {
    status.set(message || "", state || "");
  }

  function loadSavedFilters() {
    try {
      const raw = localStorage.getItem(FILTERS_LS_KEY);
      if (!raw) return;
      const f = JSON.parse(raw);
      if (!f || typeof f !== "object") return;
      if (typeof f.search === "string") currentQuery = f.search;
      if (typeof f.type === "string") filterType = f.type;
      if (typeof f.label === "string") filterLabel = f.label;
      if (typeof f.sort === "string") sortMode = f.sort;
      if (typeof f.group === "string") groupMode = f.group;
      if (typeof f.includeDone === "boolean" && els.includeDone) els.includeDone.checked = f.includeDone;
      if (els.search) els.search.value = currentQuery;
      if (els.type) els.type.value = filterType;
      if (els.label) els.label.value = filterLabel;
      if (els.sort) els.sort.value = sortMode;
      if (els.group) els.group.value = groupMode;
    } catch (_e) {   }
  }

  function saveFilters() {
    try {
      localStorage.setItem(FILTERS_LS_KEY, JSON.stringify({
        search: currentQuery,
        type: filterType,
        label: filterLabel,
        sort: sortMode,
        group: groupMode,
        includeDone: !!(els.includeDone && els.includeDone.checked),
      }));
    } catch (_e) {   }
  }

  function resetFilters() {
    try { localStorage.removeItem(FILTERS_LS_KEY); } catch (_e) {   }
    currentQuery = "";
    filterType = "";
    filterLabel = "";
    sortMode = "updated_desc";
    groupMode = "";
    if (els.search) els.search.value = "";
    if (els.type) els.type.value = "";
    if (els.label) els.label.value = "";
    if (els.sort) els.sort.value = sortMode;
    if (els.group) els.group.value = "";
    if (els.includeDone) els.includeDone.checked = false;
    applyViewOptions();
    saveFilters();
    loadList(currentQuery);
  }

  function applyViewOptions() {
    storiesView.setView({ sort: sortMode, group: groupMode });
  }

  function composeQuery() {
    const parts = [];
    if (currentQuery) parts.push(currentQuery);
    if (filterType) parts.push(`type:${filterType}`);
    if (filterLabel) parts.push(`label:"${filterLabel.replace(/"/g, "")}"`);
    return parts.join(" ");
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
    mode.setStoriesEnabled(on);
  }

  function renderList(data) {
    const stories = (data && data.stories) || [];
    storiesView.setStories(stories);
  }

  function renderLabelFilter(stories) {
    if (!els.label) return;
    const labels = new Set();
    for (const s of stories || []) {
      for (const l of (s.labels || [])) labels.add(typeof l === "string" ? l : l && l.name);
    }
    const current = els.label.value;
    while (els.label.options.length > 1) els.label.remove(1);
    for (const name of [...labels].filter(Boolean).sort((a, b) => a.localeCompare(b))) {
      const opt = document.createElement("option");
      opt.value = name;
      opt.textContent = name;
      els.label.appendChild(opt);
    }
    if (filterLabel && labels.has(filterLabel)) els.label.value = filterLabel;
    else els.label.value = current && labels.has(current) ? current : "";
  }

  function syncSelectionUi() {
    if (els.selectionBar) els.selectionBar.hidden = selectedIds.size === 0;
    if (els.selectionCount) els.selectionCount.textContent = `${selectedIds.size} selected`;
  }

  function selectedStories() {
    const list = (lastData && lastData.stories) || [];
    return list.filter((s) => selectedIds.has(String(s.id)));
  }

  let agentNamesPromise = null;
  function fetchAgentNames() {
    if (!agentNamesPromise) {
      agentNamesPromise = fetch("/v1/agents", { cache: "no-store" })
        .then((r) => (r.ok ? r.json() : { data: [] }))
        .then((body) => {
          const list = Array.isArray(body && body.data) ? body.data : [];
          return new Set(list.map((a) => a && a.name).filter(Boolean));
        })
        .catch(() => {
          agentNamesPromise = null;
          return new Set();
        });
    }
    return agentNamesPromise;
  }

  async function shortcutToolName(base) {
    const names = await fetchAgentNames();
    if (names.has(`mcp_shortcut_${base}`)) return `mcp_shortcut_${base}`;
    if (names.has(base)) return base;
    return null;
  }

  async function shortcutToolingBlock() {
    const getStory = await shortcutToolName("shortcut_get_story");
    const search = await shortcutToolName("shortcut_search_stories");
    const labels = await shortcutToolName("shortcut_list_labels");
    const me = await shortcutToolName("shortcut_me");
    const lines = [
      `Shortcut tooling is available — use it instead of guessing:`,
    ];
    if (getStory) lines.push(`- \`${getStory}\` with the story id fetches the full description + comments of one story.`);
    if (search) lines.push(`- \`${search}\` finds related or duplicate stories (search by title keywords, labels, state).`);
    if (labels) lines.push(`- \`${labels}\` lists the workspace labels if you need to reason about them.`);
    if (me) lines.push(`- \`${me}\` tells you who the authenticated Shortcut user is.`);
    if (!getStory && !search && !labels && !me) {
      lines.push(`- No Shortcut tool is registered right now; say so and answer from the data below only — do NOT invent story content.`);
    } else {
      lines.push(`- Story ids are the numeric part of sc-<id>; the app_url links open the story in Shortcut.`);
    }
    return lines.join("\n");
  }

  async function bulkChatPrompt(items) {
    const lines = items.map((s) => `- sc-${s.id}: ${s.name || ""}${s.app_url ? ` (${s.app_url})` : ""}`);
    const tooling = await shortcutToolingBlock();
    return `Here are ${items.length} of my Shortcut stories:\n${lines.join("\n")}\n\n${tooling}\n\n`
      + `Summarise them: 1) per-story one-liner (fetch full details with the get-story tool when the title alone is not enough), 2) themes and duplicates, 3) what to do next. `
      + `Answer in the user's chat language.`;
  }

  async function storyChatPrompt(story) {
    if (!story || story.id == null) return "";
    const bits = [
      `sc-${story.id}${story.name ? `: ${story.name}` : ""}`,
      story.story_type ? `type: ${story.story_type}` : null,
      story.estimate != null ? `estimate: ${story.estimate}` : null,
      (story.labels || []).length ? `labels: ${(story.labels || []).map((l) => (typeof l === "string" ? l : l && l.name)).filter(Boolean).join(", ")}` : null,
      story.app_url ? `url: ${story.app_url}` : null,
    ].filter(Boolean);
    const tooling = await shortcutToolingBlock();
    return `Talk about my Shortcut story ${bits.join(" · ")}.\n\n${tooling}\n\n`
      + `Start by fetching the full story (description + comments) with the get-story tool if it is registered, then answer the user's question about it. `
      + `Answer in the user's chat language.`;
  }

  function openInChat(prompt) {
    const btn = document.getElementById("mode-discussion-btn");
    if (btn) btn.click();
    chat.sendNew(prompt);
  }

  function copyStoryLinks(items) {
    const links = items.map((s) => s.app_url).filter(Boolean);
    if (!links.length) return;
    const text = links.join("\n");
    const done = () => window.nagentUi.showToast(`${links.length} story link(s) copied`, "ok");
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(done, () => window.nagentUi.showToast("Copy failed", "error"));
    } else {
      window.nagentUi.showToast("Clipboard not available", "error");
    }
  }

  let lastData = null;
  let listInFlight = null;
  let listAbort = null;
  let listGen = 0;
  let detailId = null;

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
    if (!hadList) {
      storiesView.setListState("loading");
    }
    const promise = (async () => {
      try {
        const q = new URLSearchParams();
        const composed = composeQuery();
        if (composed) q.set("query", composed);
        if (els.includeDone?.checked) q.set("include_done", "true");
        q.set("limit", "50");
        const body = await apiFetch(`${LIST_PATH}?${q.toString()}`, signal);
        if (gen !== listGen) return;
        lastData = body.data;
        renderList(body.data);
        renderLabelFilter((body.data && body.data.stories) || []);
        const live = new Set(((body.data && body.data.stories) || []).map((s) => String(s.id)));
        for (const id of [...selectedIds]) if (!live.has(id)) selectedIds.delete(id);
        syncSelectionUi();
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
    detailId = null;
  }

  function openOverlay() {
    if (els.overlay) els.overlay.hidden = false;
  }

  function renderDetail(data) {
    storyDetail.setDetail(data);
  }

  async function openStory(id) {
    setStatus("Loading story…", "pending");
    try {
      const body = await apiFetch(`${LIST_PATH}/${encodeURIComponent(id)}`);
      renderDetail(body.data);
      detailId = String(id);
      openOverlay();
      setStatus("", "");
    } catch (e) {
      setStatus(`Failed to load story ${id}: ${e.message}`, "error");
    }
  }

  function visibleIds() {
    return ((lastData && lastData.stories) || []).map((s) => String(s.id));
  }

  function neighbour(delta) {
    if (detailId == null) return null;
    const ids = visibleIds();
    const at = ids.indexOf(detailId);
    if (at < 0) return null;
    const next = ids[at + delta];
    return next == null ? null : next;
  }

  const api = {
    peek(delta) {
      return neighbour(delta);
    },
  };

  let domWired = false;
  function init() {
    collectEls();
    if (!els.list) return;

    loadSavedFilters();
    applyViewOptions();

    if (!domWired) {
      domWired = true;
      document.addEventListener("modechange", (e) => {
        if (e.detail && e.detail.mode === "stories" && tabVisible) {
          closeOverlay();
          loadList(currentQuery);
        }
      });

      document.addEventListener("integrationsupdated", () => {
        refreshTabVisibility();
      });

      document.addEventListener("keydown", (e) => {
        if (e.key === "Escape" && els.overlay && !els.overlay.hidden) {
          closeOverlay();
        }
      });
    }

    if (els.refresh) {
      els.refresh.addEventListener("click", () => loadList(currentQuery));
    }
    if (els.reset) {
      els.reset.addEventListener("click", resetFilters);
    }
    if (els.type) {
      els.type.addEventListener("change", () => {
        filterType = els.type.value;
        saveFilters();
        loadList(currentQuery);
      });
    }
    if (els.label) {
      els.label.addEventListener("change", () => {
        filterLabel = els.label.value;
        saveFilters();
        loadList(currentQuery);
      });
    }
    if (els.sort) {
      els.sort.addEventListener("change", () => {
        sortMode = els.sort.value;
        applyViewOptions();
        saveFilters();
      });
    }
    if (els.group) {
      els.group.addEventListener("change", () => {
        groupMode = els.group.value;
        applyViewOptions();
        saveFilters();
      });
    }
    if (els.bulkChat) {
      els.bulkChat.addEventListener("click", () => {
        void bulkChatPrompt(selectedStories()).then((p) => openInChat(p));
      });
    }
    if (els.bulkCopy) {
      els.bulkCopy.addEventListener("click", () => copyStoryLinks(selectedStories()));
    }
    if (els.overlay) {
      els.overlay.addEventListener("click", (e) => {
        if (e.target === els.overlay) closeOverlay();
      });
    }
    if (els.includeDone) {
      els.includeDone.addEventListener("change", () => {
        saveFilters();
        loadList(currentQuery);
      });
    }
    if (els.search) {
      let timer = null;
      els.search.addEventListener("input", () => {
        if (timer) clearTimeout(timer);
        timer = setTimeout(() => {
          currentQuery = els.search.value.trim();
          saveFilters();
          loadList(currentQuery);
        }, 400);
      });
      els.search.addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          if (timer) clearTimeout(timer);
          currentQuery = els.search.value.trim();
          saveFilters();
          loadList(currentQuery);
        }
      });
    }

    refreshTabVisibility();
  }

  document.addEventListener("nagent:stories-open", (e) => {
    const id = e.detail?.id;
    if (id != null) openStory(id);
  });

  document.addEventListener("nagent:stories-close", () => closeOverlay());

  document.addEventListener("nagent:stories-nav", (e) => {
    const delta = e.detail?.delta || 0;
    const next = neighbour(delta);
    if (next != null) openStory(next);
  });

  document.addEventListener("nagent:stories-chat", (e) => {
    const story = e.detail?.story;
    void storyChatPrompt(story).then((p) => { if (p) openInChat(p); });
  });

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
  // As a module this script evaluates once, on the first shell clone; the
  // app-shell-mounted listener re-collects and re-wires after a shell
  // re-clone (logout -> login).
  window.addEventListener("app-shell-mounted", init);

  return api;
})();
