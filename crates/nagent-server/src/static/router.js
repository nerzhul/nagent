(function () {
  "use strict";

  function parseHash() {
    const parts = (location.hash || "")
      .replace(/^#\/?/, "")
      .split("/")
      .filter(Boolean);
    return { mode: parts[0] || "", section: parts[1] || "" };
  }

  function routeFor(mode, section) {
    return "#/" + mode + (mode === "settings" && section ? "/" + section : "");
  }

  function replaceHash(url) {
    try {
      history.replaceState(null, "", location.pathname + location.search + url);
    } catch (_e) {
      // replaceState throws in sandboxed iframes; the URL just stays stale.
    }
  }

  function applyFromHash(dispatch) {
    const api = globalThis.__nagentMode;
    if (!api || typeof api.show !== "function") return;
    const p = parseHash();
    api.show(p.mode, p.section, { dispatch });
  }

  globalThis.__nagentRouter = {
    pending: parseHash(),
    routeFor,
    replace: replaceHash,
    go(mode, section) {
      const url = routeFor(mode, section);
      if (location.hash === url) applyFromHash(true);
      else location.hash = url;
    },
    applyFromHash,
    consumePending() {
      const p = this.pending;
      this.pending = { mode: "", section: "" };
      return p;
    },
  };

  if (!globalThis.__nagentRouterWired) {
    globalThis.__nagentRouterWired = true;
    globalThis.addEventListener("hashchange", () => {
      globalThis.__nagentRouter?.applyFromHash?.(true);
    });
    globalThis.addEventListener("app-shell-mounted", () => {
      const router = globalThis.__nagentRouter;
      const modeApi = globalThis.__nagentMode;
      if (!router || !modeApi) return;
      const p = router.consumePending();
      if (p && p.mode) modeApi.show(p.mode, p.section, { dispatch: false });
      else modeApi.resyncHash?.();
    });
  }
})();
