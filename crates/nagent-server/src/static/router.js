const routeCallbacks = [];

export function parseHash() {
  const parts = (location.hash || "")
    .replace(/^#\/?/, "")
    .split("/")
    .filter(Boolean);
  return { mode: parts[0] || "", section: parts[1] || "", subtab: parts[2] || "" };
}

function routeFor(mode, section, subtab) {
  if (!section) return "#/" + mode;
  if (mode === "settings") {
    return subtab
      ? "#/" + mode + "/" + section + "/" + subtab
      : "#/" + mode + "/" + section;
  }
  if (mode === "discussion") return "#/" + mode + "/" + section;
  return "#/" + mode;
}

function replaceHash(url) {
  try {
    history.replaceState(null, "", location.pathname + location.search + url);
  } catch (_e) {
  }
}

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
  go(mode, section, subtab) {
    const url = routeFor(mode, section, subtab);
    if (location.hash === url) applyFromHash(true);
    else location.hash = url;
  },
  applyFromHash,
};

window.addEventListener("hashchange", () => applyFromHash(true));

window.addEventListener("app-shell-mounted", () => {
  pending = parseHash();
  const p = pending;
  pending = { mode: "", section: "", subtab: "" };
  dispatchRoute(p, false);
});
