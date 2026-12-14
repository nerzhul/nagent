// Unit tests for the reasoning capability selector state machine
// (plan 1797985400000 R1-e / R4). `chat/reasoning-caps.js` is pure
// (no DOM, no storage), so it imports directly under Deno.
//
// Run with: deno test scripts/verify-reasoning-caps.ts

import { assert, assertEquals } from "jsr:@std/assert@1";

const {
  ALL_REASONING_LEVELS,
  buildCapabilityMap,
  registerReasoningCaps,
  reasoningCapsFor,
  resolveReasoningOptions,
} = await import(
  "../crates/nagent-server/src/static/chat/reasoning-caps.js"
);

Deno.test("unknown capabilities keep every level and never badge", () => {
  for (const known of [undefined, null, "banana"]) {
    const { options, dropped } = resolveReasoningOptions(known, "high");
    assertEquals(options, [...ALL_REASONING_LEVELS]);
    assertEquals(dropped, false);
  }
});

Deno.test("a full-capability model keeps every level", () => {
  const { options, dropped } = resolveReasoningOptions(
    ["low", "medium", "high"],
    "medium",
  );
  assertEquals(options, ["off", "auto", "low", "medium", "high"]);
  assertEquals(dropped, false);
});

Deno.test("a subset model filters the levels and badges a dropped one", () => {
  const { options, dropped } = resolveReasoningOptions(["medium"], "high");
  assertEquals(
    options,
    ["off", "auto", "medium", "high"],
    "the dropped level stays visible (fail-open) so the select never blanks",
  );
  assertEquals(dropped, true);
});

Deno.test("off and auto are always offered, even with no levels", () => {
  const { options, dropped } = resolveReasoningOptions([], "low");
  assertEquals(options, ["off", "auto", "low"]);
  assertEquals(dropped, true);
});

Deno.test("auto and off are never flagged as dropped", () => {
  for (const current of ["auto", "off"]) {
    const { dropped } = resolveReasoningOptions(["medium"], current);
    assertEquals(dropped, false, `${current} must never badge`);
  }
});

Deno.test("the capability map keeps hints and skips hint-less models", () => {
  const map = buildCapabilityMap([
    {
      provider: "internal",
      models: [
        { id: "qwen3:32b", full_id: "internal/qwen3:32b", reasoning: { levels: ["low", "high", "banana"] } },
        { id: "llama3.1", full_id: "internal/llama3.1" },
      ],
    },
    {
      provider: "perso",
      models: [
        { id: "claude-sonnet-4-5", full_id: "perso/claude-sonnet-4-5", reasoning: { levels: [] } },
      ],
    },
  ]);
  assertEquals(map.get("internal/qwen3:32b"), ["low", "high"]);
  assertEquals(map.get("internal/llama3.1"), undefined);
  assertEquals(map.get("perso/claude-sonnet-4-5"), []);
});

Deno.test("registerReasoningCaps round-trips through reasoningCapsFor", () => {
  registerReasoningCaps([
    {
      models: [
        { id: "qwen3:32b", full_id: "internal/qwen3:32b", reasoning: { levels: ["medium"] } },
      ],
    },
  ]);
  assertEquals(reasoningCapsFor("internal/qwen3:32b"), ["medium"]);
  assertEquals(reasoningCapsFor("internal/other"), undefined);
  assertEquals(reasoningCapsFor(""), undefined);
  registerReasoningCaps([]);
  assertEquals(reasoningCapsFor("internal/qwen3:32b"), undefined);
  assert(ALL_REASONING_LEVELS.includes("medium"));
});