import { reactive } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { MENTION_KINDS, currentMentionToken } from "./mentions-core.js";

export {
  MENTION_KINDS,
  parseMentions,
  stripMention,
  currentMentionToken,
} from "./mentions-core.js";

export const mentionState = reactive({
  open: false,
  matches: [],
  activeIndex: 0,
  tokenStart: -1,
});

export function closeMentionMenu() {
  mentionState.open = false;
  mentionState.matches = [];
  mentionState.activeIndex = -1;
  mentionState.tokenStart = -1;
}

export function applyMentionMatch(match) {
  const input = document.getElementById("chat-input");
  if (!input || mentionState.tokenStart < 0) {
    closeMentionMenu();
    return;
  }
  const value = input.value;
  const before = value.slice(0, mentionState.tokenStart);
  const after = value.slice(mentionState.tokenStart).replace(/^@[a-z]*/i, "");
  const insert = match.kind === "diff" ? "@diff " : `@${match.kind}:`;
  const next = before + insert + after;
  input.value = next;
  document.dispatchEvent(new CustomEvent("nagent:composer-set-text", {
    detail: { text: next },
  }));
  closeMentionMenu();
  input.focus();
  const caret = (before + insert).length;
  if (input.setSelectionRange) input.setSelectionRange(caret, caret);
}

export function updateMentions(input) {
  const token = currentMentionToken(input);
  if (!token) {
    closeMentionMenu();
    return;
  }
  const matches = MENTION_KINDS.filter((k) => k.kind.startsWith(token.token));
  mentionState.matches = matches;
  mentionState.tokenStart = token.start;
  mentionState.activeIndex = 0;
  mentionState.open = matches.length > 0;
}

export function mentionKeydown(e) {
  if (!mentionState.open || mentionState.matches.length === 0) return false;
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    e.stopImmediatePropagation();
    const n = mentionState.matches.length;
    mentionState.activeIndex = (mentionState.activeIndex + (e.key === "ArrowDown" ? 1 : -1) + n) % n;
    return true;
  }
  if (e.key === "Enter" || e.key === "Tab") {
    e.preventDefault();
    e.stopImmediatePropagation();
    applyMentionMatch(mentionState.matches[mentionState.activeIndex]);
    return true;
  }
  if (e.key === "Escape") {
    e.stopImmediatePropagation();
    closeMentionMenu();
    return true;
  }
  return false;
}