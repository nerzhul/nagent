import { isWired, markWired } from "/static/wired.js";

const DRAWERS = [
  { name: "docs", root: "chat-docs", panel: "chat-docs-panel", trigger: "chat-docs-btn", close: "chat-docs-close", scrim: "chat-docs-scrim" },
  { name: "env", root: "chat-env", panel: "chat-env-panel", trigger: "chat-env-btn", close: "chat-env-close", scrim: "chat-env-scrim" },
  { name: "activity", root: "chat-activity", panel: "chat-activity-panel", trigger: "chat-activity-btn", close: "chat-activity-close", scrim: "chat-activity-scrim" },
  { name: "settings", root: "chat-sheet", panel: "chat-sheet-panel", trigger: "chat-settings-btn", close: "chat-sheet-close", scrim: "chat-sheet-scrim" },
];

const state = new Map(); 
let wired = false;

function focusable(entry) {
  if (!entry?.panel) return [];
  return Array.from(
    entry.panel.querySelectorAll(
      'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
    ),
  ).filter((el) => el.offsetParent !== null);
}

function entryOf(name) {
  return state.get(name) ?? null;
}

export function isDrawerOpen(name) {
  const entry = entryOf(name);
  return !!entry && entry.root.dataset.open === "true";
}

export function openDrawer(name) {
  const entry = entryOf(name);
  if (!entry || isDrawerOpen(name)) return;

  for (const other of state.keys()) {
    if (other !== name) closeDrawer(other, { restoreFocus: false });
  }
  entry.lastFocused = document.activeElement;
  entry.root.hidden = false;

  requestAnimationFrame(() => {
    if (entry.root) entry.root.dataset.open = "true";
  });
  entry.trigger?.setAttribute("aria-expanded", "true");

  document.dispatchEvent(new CustomEvent("draweropen", { detail: { name } }));

  requestAnimationFrame(() => {
    const first = focusable(entry).find((el) => el !== entry.close);
    (first ?? entry.close)?.focus({ preventScroll: true });
  });
}

export function closeDrawer(name, { restoreFocus = true } = {}) {
  const entry = entryOf(name);
  if (!entry || !isDrawerOpen(name)) return;
  entry.root.dataset.open = "false";
  entry.trigger?.setAttribute("aria-expanded", "false");

  const done = () => {
    if (entry.root && entry.root.dataset.open === "false") entry.root.hidden = true;
  };
  if (window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches) {
    done();
  } else {
    setTimeout(done, 260);
  }
  if (restoreFocus) {
    const target = entry.lastFocused && document.contains(entry.lastFocused)
      ? entry.lastFocused
      : entry.trigger;
    target?.focus?.({ preventScroll: true });
  }
  entry.lastFocused = null;
}

export function closeAllDrawers({ restoreFocus = false } = {}) {
  for (const name of state.keys()) closeDrawer(name, { restoreFocus });
}

function onKeydown(e) {
  const current = [...state.values()].find((entry) => entry.root.dataset.open === "true");
  if (!current) return;
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    closeDrawer(current.name);
    return;
  }
  if (e.key !== "Tab") return;

  const items = focusable(current);
  if (!items.length) return;
  const first = items[0];
  const last = items[items.length - 1];
  if (e.shiftKey && document.activeElement === first) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && document.activeElement === last) {
    e.preventDefault();
    first.focus();
  }
}

function bind() {
  let bound = 0;
  for (const spec of DRAWERS) {
    const root = document.getElementById(spec.root);
    const panel = document.getElementById(spec.panel);
    const trigger = document.getElementById(spec.trigger);
    const close = document.getElementById(spec.close);
    const scrim = document.getElementById(spec.scrim);
    if (!root || !trigger) continue;
    bound += 1;
    state.set(spec.name, { name: spec.name, root, panel, trigger, close, scrim, lastFocused: null });
    if (isWired(root)) continue;
    markWired(root);
    trigger.addEventListener("click", () => {
      if (isDrawerOpen(spec.name)) closeDrawer(spec.name);
      else openDrawer(spec.name);
    });
    close?.addEventListener("click", () => closeDrawer(spec.name));
    scrim?.addEventListener("click", () => closeDrawer(spec.name));
  }
  if (!bound || wired) return;
  wired = true;
  document.addEventListener("keydown", onKeydown);

  document.addEventListener("modechange", (e) => {
    if (e?.detail?.mode !== "discussion") closeAllDrawers();
  });
}

window.addEventListener("app-shell-mounted", bind);
bind();

export const drawers = {
  open: openDrawer,
  close: closeDrawer,
  closeAll: closeAllDrawers,
  isOpen: isDrawerOpen,
};
