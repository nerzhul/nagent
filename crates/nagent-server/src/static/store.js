import { reactive, watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { useLocalStorage } from "/static/vue-support.js";
import { getThemeMode } from "/static/theme.js";

export const store = reactive({
  auth: { user: null, probed: false },
  sidebar: { collapsed: false, loggingOut: false },
  versions: { backend: "…", frontend: "…" },
  features: null,
  ui: { theme: "auto", badges: { prs: 0, stories: 0 } },
  chat: {
    sessionId: "",
    messages: [],
    streaming: null,
    rev: 0,
    paused: false,
    pauseReason: "",
    replaying: null,
    replayVisible: true,
    pinned: [],
    statusText: "idle",
    statusClass: "status idle",
    agentsVisible: false,
    agentsNames: "",
  },
});

export const chatRuntime = {
  inflight: null,
  currentSessionId: "",
  turnQueue: Promise.resolve(),
  deps: {},
};

const collapsedRaw = useLocalStorage("nagent.sidebar.collapsed", "0");
store.sidebar.collapsed = collapsedRaw.value === "1";

store.ui.theme = getThemeMode();

watch(
  () => store.sidebar.collapsed,
  (v) => {
    collapsedRaw.value = v ? "1" : "0";
  },
);

export function useStore() {
  return store;
}

export function refreshAuthFromGlobal() {
  const auth = window.nagentAuth;
  if (!auth) return;
  store.auth.user = auth.getUser();
  store.auth.probed = auth.isProbed();
}

export function setVersions(v) {
  if (!v) return;
  if (typeof v.backend === "string" && v.backend) store.versions.backend = v.backend;
  if (typeof v.frontend === "string" && v.frontend) store.versions.frontend = v.frontend;
}
