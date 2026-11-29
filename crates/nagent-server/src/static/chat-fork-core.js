// nagent — pure helpers for conversation forking (C5) and for the
// repair of the LLM wire shape. Extracted from chat.js so the logic
// is unit-testable without a DOM (scripts/verify-chat-fork.ts).
//
// Why this module exists: strict OpenAI-compatible upstreams
// (Mistral answers HTTP 400 / code 3230
// "invalid_request_message_order") reject a request whose
// `assistant` message carries `tool_calls` that are not immediately
// followed by the matching `tool` messages, or whose last message is
// an `assistant`. Forking a conversation at an assistant bubble that
// had tool calls used to cut those `tool` entries off, producing
// exactly that invalid body on the next turn.

/**
 * Compute the history prefix copied into a new session when the user
 * forks at the message `messageId`.
 *
 * The prefix runs up to and including the fork-point message. When
 * that message is an assistant turn with `tool_calls`, the `tool`
 * entries that answer those calls (the immediately following
 * `role: "tool"` records) are included too, so the forked prefix
 * stays a valid `assistant(tool_calls) -> tool…` sequence on the
 * wire. Tool entries that were still awaiting approval in the parent
 * session keep their wait text but lose `needs_approval` / `prompt`:
 * the server-side pending entry is keyed to the parent session id,
 * so an approval card rendered in the fork could never resolve.
 *
 * Returns a new array of shallow-copied records; `[]` when
 * `messageId` is not found.
 *
 * @param {any[]} history
 * @param {string} messageId
 * @returns {any[]}
 */
export function computeForkPrefix(history, messageId) {
  const msgs = Array.isArray(history) ? history : [];
  const idx = msgs.findIndex((m) => m && m.id === messageId);
  if (idx === -1) return [];
  let end = idx + 1;
  const point = msgs[idx];
  if (
    point.role === "assistant"
    && Array.isArray(point.tool_calls)
    && point.tool_calls.length > 0
  ) {
    while (end < msgs.length && msgs[end] && msgs[end].role === "tool") {
      end += 1;
    }
  }
  return msgs.slice(0, end).map((m) => {
    const copy = { ...m };
    if (copy.role === "tool" && copy.needs_approval) {
      copy.needs_approval = false;
      copy.prompt = null;
    }
    return copy;
  });
}

function hasWireContent(content) {
  if (content == null) return false;
  if (typeof content === "string") return content !== "";
  if (Array.isArray(content)) return content.length > 0;
  return true;
}

/**
 * Project a persisted history array onto the wire shape sent to
 * `/v1/chat/completions`, repairing the tool-call pairing:
 *
 * - `system` records are dropped (the caller prepends the system
 *   prompt itself);
 * - an `assistant` record only keeps the `tool_calls` that are
 *   answered by the immediately following `tool` records — an
 *   unanswered call is stripped, because strict upstreams reject the
 *   `assistant(tool_calls) -> user` sequence;
 * - a `tool` record whose `tool_call_id` survived nowhere is
 *   dropped (orphan result);
 * - an `assistant` record left with neither content nor tool_calls
 *   is dropped.
 *
 * The input array and its records are not mutated.
 *
 * @param {any[]} history
 * @returns {any[]}
 */
export function toWireMessages(history) {
  const msgs = (Array.isArray(history) ? history : [])
    .map((m) => ({ ...(m || {}) }));
  const n = msgs.length;
  const liveCallIds = new Set();
  for (let i = 0; i < n; i += 1) {
    const m = msgs[i];
    if (m.role !== "assistant") continue;
    if (!Array.isArray(m.tool_calls) || m.tool_calls.length === 0) continue;
    const ids = new Set(m.tool_calls.map((tc) => tc && tc.id));
    const covered = new Set();
    let j = i + 1;
    while (j < n && msgs[j].role === "tool" && ids.has(msgs[j].tool_call_id)) {
      covered.add(msgs[j].tool_call_id);
      j += 1;
    }
    m.tool_calls = m.tool_calls.filter((tc) => tc && covered.has(tc.id));
    for (const tc of m.tool_calls) liveCallIds.add(tc.id);
  }
  const out = [];
  for (const m of msgs) {
    if (m.role === "system") continue;
    if (m.role === "tool") {
      if (!m.tool_call_id || !liveCallIds.has(m.tool_call_id)) continue;
      const t = {
        role: "tool",
        tool_call_id: m.tool_call_id,
        content: m.content == null ? "" : m.content,
      };
      if (m.name) t.name = m.name;
      out.push(t);
      continue;
    }
    const w = { role: m.role, content: m.content == null ? "" : m.content };
    if (m.role === "assistant" && Array.isArray(m.tool_calls) && m.tool_calls.length > 0) {
      w.tool_calls = m.tool_calls;
    } else if (m.role === "assistant" && !hasWireContent(w.content)) {
      continue;
    }
    out.push(w);
  }
  return out;
}
