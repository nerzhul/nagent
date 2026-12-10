const MAX_VISIBLE = 5;
const timers = new WeakMap();
let root = null;

function ensureRoot() {
  if (root && root.isConnected) return root;
  root = document.getElementById("toast-root");
  if (!root) {
    root = document.createElement("div");
    root.id = "toast-root";
    root.className = "toast-root";
    root.setAttribute("role", "status");
    root.setAttribute("aria-live", "polite");
    document.body.appendChild(root);
  }
  return root;
}

function dismiss(el) {
  if (!el || !el.isConnected) return;
  const t = timers.get(el);
  if (t) clearTimeout(t);
  timers.delete(el);
  el.classList.add("toast-leave");
  setTimeout(() => el.remove(), 180);
}

export function toast(message, level = "info", timeoutMs) {
  const text = String(message == null ? "" : message);
  if (!text) return;
  if (level === "error") console.warn("[toast]", text);
  else console.info("[toast]", text);
  const host = ensureRoot();
  while (host.children.length >= MAX_VISIBLE && host.firstElementChild) {
    dismiss(host.firstElementChild);
  }
  const el = document.createElement("div");
  el.className = `toast toast-${level}`;
  const span = document.createElement("span");
  span.className = "toast-msg";
  span.textContent = text;
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "toast-close";
  btn.setAttribute("aria-label", "Dismiss");
  btn.textContent = "×";
  btn.addEventListener("click", () => dismiss(el));
  el.appendChild(span);
  el.appendChild(btn);
  host.appendChild(el);
  const ms = timeoutMs != null ? timeoutMs : level === "error" ? 8000 : 4000;
  if (ms > 0) timers.set(el, setTimeout(() => dismiss(el), ms));
}
