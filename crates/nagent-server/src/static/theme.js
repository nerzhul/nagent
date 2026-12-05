(function () {
  "use strict";
  const KEY = "nagent.theme";
  function stored() {
    try {
      const v = localStorage.getItem(KEY);
      if (v === "light" || v === "dark" || v === "auto") return v;
    } catch (_e) {
      return "auto";
    }
    return "auto";
  }
  function resolve(mode) {
    if (mode === "light" || mode === "dark") return mode;
    if (window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches) return "light";
    return "dark";
  }
  function apply(mode) {
    document.documentElement.dataset.theme = resolve(mode);
  }
  apply(stored());
  if (window.matchMedia) {
    const mq = window.matchMedia("(prefers-color-scheme: light)");
    const onOsChange = () => {
      if (stored() === "auto") apply("auto");
    };
    if (mq.addEventListener) mq.addEventListener("change", onOsChange);
    else if (mq.addListener) mq.addListener(onOsChange);
  }
  window.__nagentTheme = {
    mode: stored,
    set(mode) {
      try {
        localStorage.setItem(KEY, mode);
      } catch (_e) {
        return;
      }
      apply(mode);
      document.dispatchEvent(new CustomEvent("nagent:theme-changed", {
        detail: { mode, theme: document.documentElement.dataset.theme },
      }));
    },
  };
})();
