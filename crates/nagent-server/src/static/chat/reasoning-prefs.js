import { lsGet, lsSet, lsGetBool } from "/static/chat/prefs.js";

export const REASONING_LEVEL_KEY = "nagent.chat.reasoningLevel";
export const REASONING_EXPAND_KEY = "nagent.chat.reasoningExpand";

export const REASONING_LEVELS = ["off", "auto", "low", "medium", "high"];

export function getReasoningLevel() {
  const v = lsGet(REASONING_LEVEL_KEY);
  return REASONING_LEVELS.includes(v) ? v : "auto";
}

export function setReasoningLevel(level) {
  if (REASONING_LEVELS.includes(level)) lsSet(REASONING_LEVEL_KEY, level);
}

export function expandReasoningByDefault() {
  return lsGetBool(REASONING_EXPAND_KEY, false);
}

export function setExpandReasoningByDefault(on) {
  lsSet(REASONING_EXPAND_KEY, on ? "1" : "0");
}