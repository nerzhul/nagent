// Hash router: owns URL parsing/writing and hashchange dispatch. View state
// lives in mode.js, which subscribes through onRoute(); the router never
// imports the mode module, keeping the import graph acyclic.
const routeCallbacks = [];

function parseHash() {
  const parts = (location.hash || "")
    .replace(/^#\/?/, "")
    .split("/")
    .filter(Boolean);
  return { mode: parts[0] || "", section: parts[1] || "" };
}

function routeFor(mode, section) {
  if (!section) return "#/" + mode;
  if (mode === "settings" || mode === "discussion") return "#/" + mode + "/" + section;
  return "#/" + mode;
}

function replaceHash(url) {
  try {
    history.replaceState(null, "", location.pathname + location.search + url);
  } catch (_e) {
  }
}

// Unconsumed deep-link route. mode.js reads it during boot to avoid
// mirroring the stored mode into the hash before the deep link is applied.
let pending = parseHash();

export function onRoute(cb) {
  routeCallbacks.push(cb);
}

export function getPendingRoute() {
  return pending;
}

function dispatchRoute(p, dispatch) {
  for (const cb of routeCallbacks) cb(p, dispatch);
}

function applyFromHash(dispatch) {
  const p = parseHash();
  pending = p;
  dispatchRoute(p, dispatch);
}

export const router = {
  routeFor,
  replace: replaceHash,
  go(mode, section) {
    const url = routeFor(mode, section);
    if (location.hash === url) applyFromHash(true);
    else location.hash = url;
  },
  applyFromHash,
};

window.addEventListener("hashchange", () => applyFromHash(true));

window.addEventListener("app-shell-mounted", () => {
  // The original classic script re-ran (and re-parsed the hash) on every
  // shell clone; as a module this listener is the explicit equivalent, so
  // a re-login restores the mode that was in the hash at logout time.
  pending = parseHash();
  const p = pending;
  pending = { mode: "", section: "" };
  dispatchRoute(p, false);
});