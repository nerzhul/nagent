const wiredElements = new WeakSet();

export function isWired(el) {
  return wiredElements.has(el);
}

export function markWired(el) {
  wiredElements.add(el);
}

export function wireOnce(el, wire) {
  if (!el || wiredElements.has(el)) return false;
  wiredElements.add(el);
  wire();
  return true;
}
