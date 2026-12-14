// Unit tests for the reasoning preference keys (plan 1797985400000
// R4): the level select + keep-expanded pill preference round-trip
// through localStorage. Deno >= 2.x ships a getter-only global
// `localStorage`, so the stub is installed via `defineProperty`.
//
// Run with: deno test scripts/verify-reasoning-prefs.ts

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

const {
  REASONING_LEVEL_KEY,
  REASONING_EXPAND_KEY,
  getReasoningLevel,
  setReasoningLevel,
  expandReasoningByDefault,
  setExpandReasoningByDefault,
} = await import(
  "../crates/nagent-server/src/static/chat/reasoning-prefs.js"
);

Deno.test("the level defaults to auto and round-trips", () => {
  storage.clear();
  assertEquals(getReasoningLevel(), "auto");
  setReasoningLevel("high");
  assertEquals(getReasoningLevel(), "high");
  assertEquals(storage.get(REASONING_LEVEL_KEY), "high");
  setReasoningLevel("low");
  assertEquals(getReasoningLevel(), "low");
});

Deno.test("an unknown or garbage level falls back to auto", () => {
  storage.clear();
  setReasoningLevel("turbo");
  assertEquals(getReasoningLevel(), "auto", "invalid writes are ignored");
  storage.set(REASONING_LEVEL_KEY, "banana");
  assertEquals(getReasoningLevel(), "auto", "invalid reads fall back");
});

Deno.test("the keep-expanded preference round-trips as a bool", () => {
  storage.clear();
  assertEquals(expandReasoningByDefault(), false);
  setExpandReasoningByDefault(true);
  assertEquals(expandReasoningByDefault(), true);
  assertEquals(storage.get(REASONING_EXPAND_KEY), "1");
  setExpandReasoningByDefault(false);
  assertEquals(expandReasoningByDefault(), false);
  assertEquals(storage.get(REASONING_EXPAND_KEY), "0");
});

Deno.test("a missing or foreign expand value falls back to false", () => {
  storage.clear();
  storage.set(REASONING_EXPAND_KEY, "yes");
  assertEquals(expandReasoningByDefault(), false, "only 1/true count");
  storage.set(REASONING_EXPAND_KEY, "true");
  assertEquals(expandReasoningByDefault(), true);
});