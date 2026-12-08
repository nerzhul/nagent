// Chat drawers: attachments (`#chat-docs`), environment (`#chat-env`) and
// settings (`#chat-sheet`).
//
// All three are the same component — a right-hand panel over a scrim,
// opened by one of the header's `.chat-icon-btn` buttons — so this module
// owns the shared behaviour (open/close, focus trap, Esc, scrim click,
// `aria-expanded`, motion-aware unmount) for every instance, keyed by a
// small descriptor. Only one drawer is open at a time: opening one closes
// the others, since they all cover the same edge of the screen.
//
// The controls inside the drawers are still resolved by id from their own
// modules (`chat.js`, `chat/tts.js`, `documents.js`, `integrations.js`),
// so this file never touches application state — only visibility, focus
// and the `data-open` / `[hidden]` bookkeeping the CSS transitions read.

const DRAWERS = [
  { name: "docs", root: "chat-docs", panel: "chat-docs-panel", trigger: "chat-docs-btn", close: "chat-docs-close", scrim: "chat-docs-scrim" },
  { name: "env", root: "chat-env", panel: "chat-env-panel", trigger: "chat-env-btn", close: "chat-env-close", scrim: "chat-env-scrim" },
  { name: "settings", root: "chat-sheet", panel: "chat-sheet-panel", trigger: "chat-settings-btn", close: "chat-sheet-close", scrim: "chat-sheet-scrim" },
];

const state = new Map(); // name -> { root, panel, trigger, close, scrim, lastFocused }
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
  // One panel at a time: they all slide in from the same edge, so two
  // open at once would stack and both scrims would dim each other.
  for (const other of state.keys()) {
    if (other !== name) closeDrawer(other, { restoreFocus: false });
  }
  entry.lastFocused = document.activeElement;
  entry.root.hidden = false;
  // Two frames: the panel has to be laid out at its closed transform
  // before `data-open` flips, otherwise the entry transition is skipped
  // (the element would be created already in its final position).
  requestAnimationFrame(() => {
    if (entry.root) entry.root.dataset.open = "true";
  });
  entry.trigger?.setAttribute("aria-expanded", "true");
  // Consumers that render lazily (the integrations list fetches on the
  // server) refresh from this event instead of watching `data-open`.
  document.dispatchEvent(new CustomEvent("draweropen", { detail: { name } }));
  // Land on the first real control rather than the close button, so a
  // keyboard user changes a setting instead of dismissing the panel.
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
  // Keep the panel mounted for the exit transition, then take it out of
  // the tab order. `hidden` would kill the transition, so it is applied
  // once the transform has finished.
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

/** Close every open drawer (mode switch, session switch). */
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
  // Focus trap: the drawer is modal, so Tab cycles inside it and the
  // page behind never receives focus.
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
    if (root.__nagentDrawerWired) continue;
    root.__nagentDrawerWired = true;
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
  // Leaving Discussion with a drawer open would keep a modal scrim over
  // the next view; the drawers belong to the chat, so they close with it.
  document.addEventListener("modechange", (e) => {
    if (e?.detail?.mode !== "discussion") closeAllDrawers();
  });
}

window.addEventListener("app-shell-mounted", bind);
bind();

window.__nagentDrawers = {
  open: openDrawer,
  close: closeDrawer,
  closeAll: closeAllDrawers,
  isOpen: isDrawerOpen,
};
