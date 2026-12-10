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
    if (typeof m.id === "string" && m.id) w.id = m.id;
    if (m.role === "assistant" && Array.isArray(m.tool_calls) && m.tool_calls.length > 0) {
      w.tool_calls = m.tool_calls;
    } else if (m.role === "assistant" && !hasWireContent(w.content)) {
      continue;
    }
    out.push(w);
  }
  return out;
}
