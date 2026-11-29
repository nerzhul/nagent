// Verification of chat-fork-core.js — the pure helpers behind the
// C5 fork button and the LLM wire-shape repair (chat.js imports them).
//
// The bug being fixed: forking a conversation at an assistant bubble
// that carried tool_calls cut the following `role: "tool"` entries
// off, so the next turn sent `assistant(tool_calls) -> user` (or,
// after the permission-intercept stripped the sentinel, ended on an
// `assistant`), which strict upstreams reject with HTTP 400 code
// 3230 "invalid_request_message_order".

import { assert, assertEquals } from "jsr:@std/assert@1";
import { computeForkPrefix, toWireMessages } from "../crates/nagent-server/src/static/chat-fork-core.js";

function toolCall(id: string, name = "web_fetch") {
  return { id, type: "function", function: { name, arguments: "{}" } };
}

Deno.test("computeForkPrefix: plain assistant fork stops at the bubble", () => {
  const history = [
    { id: "u1", role: "user", content: "hi" },
    { id: "a1", role: "assistant", content: "hello" },
    { id: "u2", role: "user", content: "again" },
    { id: "a2", role: "assistant", content: "ok" },
  ];
  const prefix = computeForkPrefix(history, "a1");
  assertEquals(prefix.map((m) => m.id), ["u1", "a1"]);
  // Input is not mutated.
  assertEquals(history.length, 4);
});

Deno.test("computeForkPrefix: fork at a tool-call assistant includes the tool results", () => {
  const history = [
    { id: "u1", role: "user", content: "fetch example.com" },
    { id: "a1", role: "assistant", content: "", tool_calls: [toolCall("c1")] },
    { id: "t1", role: "tool", tool_call_id: "c1", name: "web_fetch", content: "<html>…" },
    { id: "a2", role: "assistant", content: "here is the summary" },
    { id: "u2", role: "user", content: "thanks" },
  ];
  const prefix = computeForkPrefix(history, "a1");
  assertEquals(prefix.map((m) => m.id), ["u1", "a1", "t1"]);
});

Deno.test("computeForkPrefix: multiple tool entries of one round are all included", () => {
  const history = [
    { id: "u1", role: "user", content: "do two things" },
    { id: "a1", role: "assistant", content: "", tool_calls: [toolCall("c1"), toolCall("c2")] },
    { id: "t1", role: "tool", tool_call_id: "c1", content: "r1" },
    { id: "t2", role: "tool", tool_call_id: "c2", content: "r2" },
    { id: "a2", role: "assistant", content: "both done" },
  ];
  const prefix = computeForkPrefix(history, "a1");
  assertEquals(prefix.map((m) => m.id), ["u1", "a1", "t1", "t2"]);
});

Deno.test("computeForkPrefix: pending approval state is cleared on copied tool entries", () => {
  const history = [
    { id: "u1", role: "user", content: "delete it" },
    { id: "a1", role: "assistant", content: "", tool_calls: [toolCall("c1", "caldav_delete_event")] },
    {
      id: "t1",
      role: "tool",
      tool_call_id: "c1",
      name: "caldav_delete_event",
      content: "needs approval",
      needs_approval: true,
      prompt: { title: "Delete event", body: "…", danger: "high" },
    },
  ];
  const prefix = computeForkPrefix(history, "a1");
  assertEquals(prefix.length, 3);
  const tool = prefix[2];
  assertEquals(tool.role, "tool");
  assertEquals(tool.needs_approval, false);
  assertEquals(tool.prompt, null);
  assertEquals(tool.content, "needs approval");
});

Deno.test("computeForkPrefix: unknown message id yields an empty prefix", () => {
  const history = [{ id: "u1", role: "user", content: "hi" }];
  assertEquals(computeForkPrefix(history, "nope"), []);
  assertEquals(computeForkPrefix([], "u1"), []);
  assertEquals(computeForkPrefix(null as unknown as unknown[], "u1"), []);
});

Deno.test("toWireMessages: valid tool round is projected verbatim", () => {
  const history = [
    { role: "system", content: "sys" },
    { role: "user", content: "hi" },
    { role: "assistant", content: "", tool_calls: [toolCall("c1")] },
    { role: "tool", tool_call_id: "c1", name: "web_fetch", content: "payload" },
    { role: "assistant", content: "done" },
  ];
  const wire = toWireMessages(history);
  assertEquals(wire, [
    { role: "user", content: "hi" },
    { role: "assistant", content: "", tool_calls: [toolCall("c1")] },
    { role: "tool", tool_call_id: "c1", name: "web_fetch", content: "payload" },
    { role: "assistant", content: "done" },
  ]);
});

Deno.test("toWireMessages: fork-cut tool_calls are stripped and empty assistant dropped", () => {
  // The pre-fix fork shape: assistant(tool_calls) followed directly by
  // the new user message.
  const history = [
    { role: "user", content: "fetch example.com" },
    { role: "assistant", content: "", tool_calls: [toolCall("c1")] },
    { role: "user", content: "and tomorrow?" },
  ];
  const wire = toWireMessages(history);
  assertEquals(wire, [
    { role: "user", content: "fetch example.com" },
    { role: "user", content: "and tomorrow?" },
  ]);
});

Deno.test("toWireMessages: assistant with prose keeps prose when calls are stripped", () => {
  const history = [
    { role: "user", content: "hi" },
    { role: "assistant", content: "let me check", tool_calls: [toolCall("c1")] },
    { role: "user", content: "so?" },
  ];
  const wire = toWireMessages(history);
  assertEquals(wire, [
    { role: "user", content: "hi" },
    { role: "assistant", content: "let me check" },
    { role: "user", content: "so?" },
  ]);
});

Deno.test("toWireMessages: orphan tool entries are dropped", () => {
  const history = [
    { role: "user", content: "hi" },
    { role: "tool", tool_call_id: "ghost", content: "r" },
    { role: "assistant", content: "done" },
  ];
  const wire = toWireMessages(history);
  assertEquals(wire, [
    { role: "user", content: "hi" },
    { role: "assistant", content: "done" },
  ]);
});

Deno.test("toWireMessages: partial coverage keeps only answered calls", () => {
  const history = [
    { role: "user", content: "hi" },
    { role: "assistant", content: "", tool_calls: [toolCall("a"), toolCall("b")] },
    { role: "tool", tool_call_id: "a", content: "ra" },
    { role: "user", content: "ok" },
  ];
  const wire = toWireMessages(history);
  assert(wire[1].role === "assistant");
  assertEquals(wire[1].tool_calls?.map((tc: { id: string }) => tc.id), ["a"]);
  assertEquals(wire[2], { role: "tool", tool_call_id: "a", content: "ra" });
});

Deno.test("toWireMessages: input history is not mutated", () => {
  const history = [
    { role: "user", content: "hi" },
    { role: "assistant", content: "", tool_calls: [toolCall("c1")] },
    { role: "user", content: "next" },
  ];
  const snapshot = JSON.stringify(history);
  toWireMessages(history);
  assertEquals(JSON.stringify(history), snapshot);
});
