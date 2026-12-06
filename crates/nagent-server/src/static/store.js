import { reactive, watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { useLocalStorage } from "/static/vue-support.js";

// Reactive global store: the single shared state object for the Vue
// apps, replacing the `window.__nagent*` + "delegate only if the hook
// is present" layer as screens migrate. A `window.__nagent*` global is
// kept only while an external vanilla module still reads it (see the
// per-phase notes); new code imports the store directly.
//
// Slices:
// - auth: mirrors `window.nagentAuth` (user + probed) so Vue apps
//   react to login/logout without re-mounting;
// - sidebar.collapsed: persisted via useLocalStorage under the
//   existing `nagent.sidebar.collapsed` key ("1"/"0" raw format kept
//   so mode.js's clone-time reader stays compatible);
// - versions: backend/frontend version strings for the sidebar footer;
// - features: last `/api/features` payload (6c chrome reads it);
// - chat: the Discussion messages list (6c-2). `messages` is the
//   source of truth for the keyed `v-for` in `chat-messages-view.js`;
//   `streaming` holds the in-flight assistant reply (the imperative
//   island); `rev` is bumped whenever the list is reloaded wholesale
//   (session switch / history re-render) so the view re-syncs the
//   imperative bubble decorations.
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
    statusText: "idle",
    statusClass: "status idle",
    agentsVisible: false,
    agentsNames: "",
  },
});

// Non-reactive runtime handles shared by the chat modules. These live
// outside `reactive()` on purpose: `inflight.controller` is an
// AbortController whose methods require the real receiver (a Proxy
// around it throws "Illegal invocation"), and the turn queue is a
// plain Promise chain. `deps` is the runtime wiring table the modules
// fill through their `init*` functions (same pattern as
// `initSlashCommands`) so cross-module calls never need circular
// imports — every lookup happens at call time.
export const chatRuntime = {
  inflight: null,
  currentSessionId: "",
  turnQueue: Promise.resolve(),
  deps: {},
};

const collapsedRaw = useLocalStorage("nagent.sidebar.collapsed", "0");
store.sidebar.collapsed = collapsedRaw.value === "1";

if (window.__nagentTheme?.mode) store.ui.theme = window.__nagentTheme.mode();

// Two-way bridge between the raw "1"/"0" storage format (read at clone
// time by mode.js) and the boolean store slice: the sidebar toggle
// mutates the store, the watcher pushes it back into the raw ref,
// whose own watcher persists it.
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
