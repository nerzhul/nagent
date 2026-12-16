import { prDetail } from "/static/prs-detail-view.js";

(function () {
  "use strict";

  const LIST_PATH = "/api/integrations/github/prs";

  // The overlay lives in the app-shell template until auth.js mounts it,
  // so collectEls() re-resolves it on every init pass (including the
  // app-shell-mounted re-init below).
  const els = {};

  function collectEls() {
    els.overlay = document.getElementById("prs-overlay");
  }

  const FETCH_TIMEOUT_MS = 20_000;

  async function apiFetch(path) {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), FETCH_TIMEOUT_MS);
    try {
      return await window.nagentApi.get(path, { signal: ctrl.signal });
    } finally {
      clearTimeout(timer);
    }
  }

  function openOverlay() {
    if (els.overlay) els.overlay.hidden = false;
  }

  function closeOverlay() {
    if (els.overlay) els.overlay.hidden = true;
  }

  function prDetailPath(pr) {
    const [owner, repo] = String(pr.repo || "").split("/");
    return `${LIST_PATH}/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/${pr.number}`;
  }

  async function openDetail(pr, flags) {
    if (!pr || !pr.repo || pr.number == null) return;
    openOverlay();
    prDetail.setDetail({ state: "loading", pr: { number: pr.number, title: pr.title }, ci: null, shortcut: null, error: "" });
    try {
      const body = await apiFetch(prDetailPath(pr));
      const detail = (body && body.data && body.data.pr) || {};
      let ci = null;
      let shortcut = null;
      const extras = [];
      if (flags && flags.ci) {
        extras.push(
          apiFetch(`${prDetailPath(pr)}/ci`)
            .then((b) => { ci = (b && b.data && b.data.ci) || null; })
            .catch(() => { ci = { state: "unknown" }; }),
        );
      }
      if (flags && flags.stories) {
        extras.push(
          apiFetch(`${prDetailPath(pr)}/shortcut`)
            .then((b) => { shortcut = (b && b.data && b.data.shortcut) || null; })
            .catch(() => { shortcut = null; }),
        );
      }
      await Promise.all(extras);
      prDetail.setDetail({ state: "ready", pr: detail, ci, shortcut, error: "" });
    } catch (e) {
      prDetail.setDetail({
        state: "error",
        pr: { number: pr.number, title: pr.title },
        ci: null,
        shortcut: null,
        error: `Failed to load PR #${pr.number}: ${e.message}`,
      });
    }
  }

  document.addEventListener("nagent:prs-open-detail", (e) => {
    const { pr, flags } = e.detail || {};
    openDetail(pr, flags);
  });
  document.addEventListener("nagent:prs-close-detail", () => closeOverlay());
  document.addEventListener("modechange", (e) => {
    if (e.detail && e.detail.mode && e.detail.mode !== "prs") closeOverlay();
  });

  let domWired = false;
  function init() {
    collectEls();
    if (!els.overlay) return;
    els.overlay.addEventListener("click", (e) => {
      if (e.target === els.overlay) closeOverlay();
    });
    if (!domWired) {
      domWired = true;
      document.addEventListener("keydown", (e) => {
        if (e.key === "Escape" && els.overlay && !els.overlay.hidden) closeOverlay();
      });
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
  // As a module this script evaluates once, on the first shell clone; the
  // app-shell-mounted listener re-collects and re-wires after a shell
  // re-clone (logout -> login).
  window.addEventListener("app-shell-mounted", init);
})();
