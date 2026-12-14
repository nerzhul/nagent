const KEY = "nagent.chat.planModeBySession";
const LEGACY_KEY = "nagent.chat.planMode";

// One-shot cleanup of the pre-per-session key (plan 1797985400000
// ergonomics follow-up: every session now starts in Apply).
try {
  localStorage.removeItem(LEGACY_KEY);
} catch (_e) {
  // Storage unavailable: nothing to clean, the map stays empty.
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
    // Private mode / storage disabled: the mode stays in-memory for
    // this page only.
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

// Re-anchor the mode to a session: Plan is a per-session choice and
// every session starts in Apply unless the user switched it for THAT
// session. Called from `setActiveId` (the central active-session
// hook) so switches, the initial fallback pick and deletes all
// re-read the right flag.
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