import { reactive } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

function purifySvg(inner) {
  if (globalThis.DOMPurify?.sanitize) {
    return globalThis.DOMPurify.sanitize(inner, { USE_PROFILES: { svg: true } });
  }
  return inner;
}

const ICONS = {
  prs: purifySvg('<path fill="currentColor" d="M1.5 3.25a2.25 2.25 0 1 1 3 2.122v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.25 2.25 0 0 1 1.5 3.25zm5.677-.177L9.573.677A.25.25 0 0 1 10 .854V2.5h1A2.5 2.5 0 0 1 13.5 5v5.628a2.251 2.251 0 1 1-1.5 0V5a1 1 0 0 0-1-1h-1v1.646a.25.25 0 0 1-.427.177L7.177 3.427a.25.25 0 0 1 0-.354zM3.75 2.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5zm0 9.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5zm8.25.75a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0z"/>'),
  stories: purifySvg('<path fill="currentColor" d="M4 5a2 2 0 0 1 2-2h13a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a2 2 0 0 1-2-2V5zm2 0v14h13V5H6zm2 4h9v2H8V9zm0 4h9v2H8v-2zm0 4h5v2H8v-2z"/>'),
  worktrees: purifySvg('<path fill="currentColor" d="M22 11V3h-7v3H9V3H2v8h7V8h2v10h4v3h7v-8h-7v3h-2V8h2v3z"/>'),
};

const WIDGET_HREFS = {
  prs: "#/prs",
  stories: "#/stories",
  worktrees: "#/sandboxes",
};

const state = reactive({
  widgets: [
    { id: "prs", label: "Open pull requests", icon: ICONS.prs, viewBox: "0 0 16 16", href: "#/prs", state: "loading", countText: "…", hint: "" },
    { id: "stories", label: "Open stories", icon: ICONS.stories, viewBox: "0 0 24 24", href: "#/stories", state: "loading", countText: "…", hint: "" },
    { id: "worktrees", label: "Active worktrees", icon: ICONS.worktrees, viewBox: "0 0 24 24", href: "#/sandboxes", state: "loading", countText: "…", hint: "" },
  ],
});

globalThis.__nagentWelcome = {
  setWidget(id, patch) {
    const w = state.widgets.find((x) => x.id === id);
    if (!w) return;
    Object.assign(w, patch);
    if (patch.state === "disabled" || patch.state === "error") w.href = "#/settings/integrations";
    else w.href = WIDGET_HREFS[id] || "#/settings/integrations";
  },
};

document.dispatchEvent(new CustomEvent("nagent:welcome-view-ready"));

const WelcomeView = {
  setup() {
    return { widgets: state.widgets };
  },
};

function mountWelcomeView() {
  mountApp("#welcome-widgets", WelcomeView);
}

globalThis.addEventListener("app-shell-mounted", mountWelcomeView);
mountWelcomeView();
