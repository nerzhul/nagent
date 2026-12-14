// Unit tests for the per-session Plan/Apply mode store (plan
// 1797985400000 H4 + ergonomics follow-up): every session starts in
// Apply, Plan is a per-session choice, and the legacy per-browser key
// is cleaned up on load. `chat/plan-mode.js` only touches
// localStorage + document events, so minimal stubs suffice under
// Deno.
//
// Run with: deno test scripts/verify-plan-mode.ts

import { assertEquals } from "jsr:@std/assert@1";

const storage = new Map<string, string>();
Object.defineProperty(globalThis, "localStorage", {
  value: {
    getItem: (key: string): string | null => storage.get(key) ?? null,
    setItem: (key: string, value: string): void => void storage.set(key, String(value)),
    removeItem: (key: string): void => void storage.delete(key),
    clear: (): void => storage.clear(),
  },
  writable: true,
  configurable: true,
});
let events = 0;
Object.defineProperty(globalThis, "document", {
  value: {
    dispatchEvent: () => {
      events += 1;
      return true;
    },
  },
  writable: true,
  configurable: true,
});

storage.set("nagent.chat.planMode", "1");

const { getPlanMode, setPlanMode, syncPlanModeSession } = await import(
  "../crates/nagent-server/src/static/chat/plan-mode.js"
);

Deno.test("the legacy per-browser key is cleaned up on load", () => {
  assertEquals(storage.get("nagent.chat.planMode"), undefined);
});

Deno.test("every session starts in Apply by default", () => {
  syncPlanModeSession("session-a");
  assertEquals(getPlanMode(), false);
  syncPlanModeSession("session-b");
  assertEquals(getPlanMode(), false);
});

Deno.test("Plan is a per-session choice", () => {
  syncPlanModeSession("session-a");
  setPlanMode(true);
  assertEquals(getPlanMode(), true);
  assertEquals(storage.get("nagent.chat.planModeBySession"), JSON.stringify({ "session-a": "1" }));

  syncPlanModeSession("session-b");
  assertEquals(getPlanMode(), false, "session-b never opted into Plan");

  syncPlanModeSession("session-a");
  assertEquals(getPlanMode(), true, "session-a keeps its Plan flag");
});

Deno.test("switching back to Apply clears the per-session flag", () => {
  syncPlanModeSession("session-a");
  setPlanMode(false);
  assertEquals(storage.get("nagent.chat.planModeBySession"), "{}");
  assertEquals(getPlanMode(), false);
});

Deno.test("changes emit the plan-mode-changed event", () => {
  const before = events;
  syncPlanModeSession("session-c");
  setPlanMode(true);
  syncPlanModeSession("session-d");
  assertEquals(events > before, true);
});