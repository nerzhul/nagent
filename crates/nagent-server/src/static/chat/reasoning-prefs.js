import { lsGet, lsSet, lsGetBool } from "./prefs.js";

export const REASONING_LEVEL_KEY = "nagent.chat.reasoningLevel";
export const REASONING_EXPAND_KEY = "nagent.chat.reasoningExpand";

export const REASONING_LEVELS = ["off", "auto", "low", "medium", "high"];

export function getReasoningLevel() {
  const v = lsGet(REASONING_LEVEL_KEY);
  return REASONING_LEVELS.includes(v) ? v : "auto";
}

export function getReasoningLevelFor(fullId) {
  if (!fullId) return getReasoningLevel();
  const v = lsGet(`${REASONING_LEVEL_KEY}.${fullId}`);
  return REASONING_LEVELS.includes(v) ? v : getReasoningLevel();
}

export function setReasoningLevelFor(fullId, level) {
  if (!fullId || !REASONING_LEVELS.includes(level)) return;
  lsSet(`${REASONING_LEVEL_KEY}.${fullId}`, level);
}

export function expandReasoningByDefault() {
  return lsGetBool(REASONING_EXPAND_KEY, false);
}

export function setExpandReasoningByDefault(on) {
  lsSet(REASONING_EXPAND_KEY, on ? "1" : "0");
}
