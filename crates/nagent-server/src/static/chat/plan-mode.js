const KEY = "nagent.chat.planModeBySession";
const LEGACY_KEY = "nagent.chat.planMode";

try {
  localStorage.removeItem(LEGACY_KEY);
} catch (_e) {
}

function readMap() {
  try {
    const parsed = JSON.parse(localStorage.getItem(KEY) || "{}");
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch (_e) {
    return {};
  }
}

function writeMap(map) {
  try {
    localStorage.setItem(KEY, JSON.stringify(map));
  } catch (_e) {
  }
}

let currentSid = null;
let planMode = false;

function emit() {
  document.dispatchEvent(new CustomEvent("nagent:plan-mode-changed"));
}

export function getPlanMode() {
  return planMode;
}

export function syncPlanModeSession(sid) {
  const next = sid || null;
  const value = next ? readMap()[next] === "1" : false;
  if (next === currentSid && value === planMode) return;
  currentSid = next;
  planMode = value;
  emit();
}

export function setPlanMode(on) {
  const next = Boolean(on);
  if (next === planMode && currentSid) return;
  planMode = next;
  if (!currentSid) return;
  const map = readMap();
  if (planMode) map[currentSid] = "1";
  else delete map[currentSid];
  writeMap(map);
  emit();
}
