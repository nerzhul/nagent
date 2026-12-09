export function openDrawerRoot(root) {
  if (!root || root.dataset.open === "true") return;
  root.hidden = false;
  requestAnimationFrame(() => {
    root.dataset.open = "true";
  });
}

export function closeDrawerRoot(root, { remove = false, onClosed = null } = {}) {
  if (!root || root.dataset.open !== "true") return;
  root.dataset.open = "false";
  const done = () => {
    root.hidden = true;
    if (remove) root.remove();
    onClosed?.();
  };
  if (window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches) done();
  else setTimeout(done, 260);
}

export function isDrawerRootOpen(root) {
  return !!root && root.dataset.open === "true";
}
