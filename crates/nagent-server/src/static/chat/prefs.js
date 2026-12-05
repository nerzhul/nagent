export function lsGet(key) {
  try { return localStorage.getItem(key); } catch (_) { return null; }
}
export function lsSet(key, value) {
  try { localStorage.setItem(key, value); } catch (_) { return; }
}
export function lsRemove(key) {
  try { localStorage.removeItem(key); } catch (_) { return; }
}
export function lsGetBool(key, fallback) {
  const v = lsGet(key);
  if (v === null) return fallback;
  return v === "1" || v === "true";
}
export function lsGetNum(key, fallback) {
  const v = lsGet(key);
  if (v === null || v === "") return fallback;
  const n = parseFloat(v);
  return Number.isFinite(n) ? n : fallback;
}
