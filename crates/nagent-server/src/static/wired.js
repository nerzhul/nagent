// Wire-once guard for DOM elements, replacing per-element `__nagent*Wired`
// expandos. The app shell is re-cloned by Vue on remount, so the guard must
// key on the element itself: a module-level flag would block wiring of a
// fresh clone, while a WeakSet entry dies with the detached element.
const wiredElements = new WeakSet();

export function isWired(el) {
  return wiredElements.has(el);
}

export function markWired(el) {
  wiredElements.add(el);
}

// Runs `wire` only when `el` has not been wired yet; returns true when it ran.
export function wireOnce(el, wire) {
  if (!el || wiredElements.has(el)) return false;
  wiredElements.add(el);
  wire();
  return true;
}