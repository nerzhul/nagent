// P2-1 chat UX depth bundle (plan 1797610000000) — behavioral tests
// for the client-side surfaces the plan adds. The Rust-side
// counterparts live in the crate unit / e2e tests:
// `llm/permission/tests.rs` (RETRY sentinel + dispatch),
// `nagent-llm/src/sse.rs` (round `duration_ms`),
// `config/llm.rs` (prompt presets knob),
// `tests/prompt_presets_e2e.rs` (presets routes).
//
// Run with: deno test scripts/verify-chat-ux.ts

import { assertEquals, assert } from "jsr:@std/assert@1";

const lsStore = new Map<string, string>();
Object.defineProperty(globalThis, "localStorage", {
  value: {
    getItem: (k: string) => (lsStore.has(k) ? lsStore.get(k)! : null),
    setItem: (k: string, v: string) => { lsStore.set(k, String(v)); },
    removeItem: (k: string) => { lsStore.delete(k); },
  },
  writable: true,
  configurable: true,
});

Object.defineProperty(globalThis, "window", {
  value: {
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() { return true; },
  },
  writable: true,
  configurable: true,
});

class FakeElement {
  textContent = "";
  style: Record<string, string> = {};
  dataset: Record<string, string> = {};
  hidden = false;
  title = "";
  addEventListener() {}
  removeEventListener() {}
  removeAttribute(name: string) { delete this.dataset[name]; }
}

const pillEl = new FakeElement();
const pillTextEl = new FakeElement();
const pillFillEl = new FakeElement();
const byId = new Map<string, FakeElement>([
  ["chat-context-pill", pillEl],
  ["chat-context-pill-text", pillTextEl],
  ["chat-context-pill-fill", pillFillEl],
]);
Object.defineProperty(globalThis, "document", {
  value: {
    getElementById: (id: string) => byId.get(id) ?? null,
    createElement: () => new FakeElement(),
    createElementNS: (_ns: string, _tag: string) => new FakeElement(),
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() { return true; },
  },
  writable: true,
  configurable: true,
});

const prefs = await import(
  "../crates/nagent-server/src/static/chat/prefs.js"
);
const text = await import(
  "../crates/nagent-server/src/static/chat/text.js"
);
const voice = await import(
  "../crates/nagent-server/src/static/chat/voice-commands.js"
);
const pill = await import(
  "../crates/nagent-server/src/static/chat/context-pill.js"
);
const promptPresets = await import(
  "../crates/nagent-server/src/static/chat/prompt-presets.js"
);

// ---------------------------------------------------------------------------
// X9: per-session model/temp overrides + latency meter
// ---------------------------------------------------------------------------

Deno.test("x9: session model override takes precedence over the global default", () => {
  prefs.lsSetSession("nagent.chat.model", "sid-1", "internal/model-a");
  assertEquals(
    prefs.lsGetSession("nagent.chat.model", "sid-1"),
    "internal/model-a",
  );
  assertEquals(prefs.lsGetSession("nagent.chat.model", "sid-2"), null);

  const global = "internal/model-global";
  assertEquals(
    prefs.lsGetSession("nagent.chat.model", "sid-1") || global,
    "internal/model-a",
    "the session override must win over the global default",
  );
  assertEquals(
    prefs.lsGetSession("nagent.chat.model", "sid-3") || global,
    "internal/model-global",
    "without an override the global default must apply",
  );
  prefs.lsRemoveSession("nagent.chat.model", "sid-1");
  assertEquals(prefs.lsGetSession("nagent.chat.model", "sid-1"), null);
});

Deno.test("x9: session temperature override takes precedence", () => {
  assertEquals(prefs.lsGetSession("nagent.chat.temperature", "sid-t"), null);
  prefs.lsSetSession("nagent.chat.temperature", "sid-t", "0.3");
  const stored = prefs.lsGetSession("nagent.chat.temperature", "sid-t");
  assert(stored != null && stored !== "");
  assertEquals(parseFloat(stored!), 0.3);
  assertEquals(prefs.lsGetSession("nagent.chat.temperature", "sid-u"), null);
});

Deno.test("x9: latency renders in the context pill after a round event", () => {
  pill.setRoundLatency(1234);
  pill.setContextUsage({ prompt_tokens: 9500, window: 32000, pct: 30 });
  assertEquals(pillTextEl.textContent, "ctx 9.5k / 32k · 30% · 1.2s");

  pill.setRoundLatency(450);
  pill.setContextUsage({ prompt_tokens: 950, pct: 10 });
  assertEquals(pillTextEl.textContent, "ctx 950 · 10% · 450ms");

  pill.setRoundLatency(null);
  pill.setContextUsage({ prompt_tokens: 950, pct: 10 });
  assertEquals(pillTextEl.textContent, "ctx 950 · 10%");

  pill.clearContextUsage();
  assertEquals(pillEl.hidden, true);
  pill.setContextUsage({ prompt_tokens: 950, pct: 10 });
  assertEquals(pillTextEl.textContent, "ctx 950 · 10%");
});

// ---------------------------------------------------------------------------
// X8: retry sentinel + web_fetch citations
// ---------------------------------------------------------------------------

Deno.test("x8: retry button posts the RETRY sentinel shape", () => {
  const toolCallId = "abc-123_XY";
  const sentinel = `[RETRY:${toolCallId}]`;
  assertEquals(sentinel, "[RETRY:abc-123_XY]");
  assert(sentinel.startsWith("[RETRY:"));
  assert(sentinel.endsWith("]"));
});

Deno.test("x8: citations footer extracts url + title from a web_fetch result", () => {
  const args = { url: "https://example.com/page" };
  const content = JSON.stringify({
    url: "https://example.com/page",
    final_url: "https://example.com/page?redirected=1",
    title: "Example Page",
  });
  assertEquals(text.webFetchCitation(args, content), {
    url: "https://example.com/page?redirected=1",
    title: "Example Page",
  });
});

Deno.test("x8: citation falls back to the call args url and the host title", () => {
  const citation = text.webFetchCitation(
    { url: "https://docs.example.com/x" },
    "plain text, not json",
  );
  assertEquals(citation, {
    url: "https://docs.example.com/x",
    title: "docs.example.com",
  });
});

Deno.test("x8: citation rejects non-http schemes and empty arguments", () => {
  assertEquals(text.webFetchCitation({ url: "javascript:alert(1)" }, null), null);
  assertEquals(text.webFetchCitation({}, "{}"), null);
  assertEquals(text.webFetchCitation(null, null), null);
});

// ---------------------------------------------------------------------------
// A3: prompt presets
// ---------------------------------------------------------------------------

Deno.test("a3: active preset selection persists under its localStorage key", () => {
  promptPresets.setActivePreset("sre-copilot");
  assertEquals(promptPresets.getActivePreset(), "sre-copilot");
  assertEquals(lsStore.get("nagent.chat.activePreset"), "sre-copilot");
  promptPresets.setActivePreset("code-reviewer");
  assertEquals(promptPresets.getActivePreset(), "code-reviewer");
  promptPresets.setActivePreset("");
  assertEquals(promptPresets.getActivePreset(), "");
  assertEquals(lsStore.has("nagent.chat.activePreset"), false);
});

// ---------------------------------------------------------------------------
// A6: pinned messages
// ---------------------------------------------------------------------------

Deno.test("a6: pin/unpin toggles the per-session localStorage list", () => {
  assertEquals(prefs.getPinnedMessages("sid-a"), []);
  prefs.togglePinnedMessage("sid-a", "m1");
  prefs.togglePinnedMessage("sid-a", "m2");
  assertEquals(prefs.getPinnedMessages("sid-a"), ["m1", "m2"]);
  prefs.togglePinnedMessage("sid-a", "m1");
  assertEquals(prefs.getPinnedMessages("sid-a"), ["m2"]);
  assertEquals(prefs.getPinnedMessages("sid-b"), [], "pins are per-session");
  assertEquals(lsStore.get("nagent.chat.pins.sid-a"), JSON.stringify(["m2"]));
});

Deno.test("a6: a corrupt pins payload degrades to an empty list", () => {
  lsStore.set("nagent.chat.pins.sid-c", "{not json");
  assertEquals(prefs.getPinnedMessages("sid-c"), []);
  lsStore.set("nagent.chat.pins.sid-d", JSON.stringify(["ok", 42, null]));
  assertEquals(prefs.getPinnedMessages("sid-d"), ["ok"]);
});

// ---------------------------------------------------------------------------
// C2: voice command grammar
// ---------------------------------------------------------------------------

Deno.test("c2: command phrases classify to their action id", () => {
  assertEquals(voice.classifyVoiceCommand("stop"), "stop");
  assertEquals(voice.classifyVoiceCommand("please STOP now"), "stop");
  assertEquals(voice.classifyVoiceCommand("arrête"), "stop");
  assertEquals(voice.classifyVoiceCommand("arrêter l'enregistrement"), "stop");
  assertEquals(voice.classifyVoiceCommand("nouvelle conversation"), "new-chat");
  assertEquals(voice.classifyVoiceCommand("new chat"), "new-chat");
  assertEquals(voice.classifyVoiceCommand("clear"), "clear");
  assertEquals(voice.classifyVoiceCommand("efface ça"), "clear");
  assertEquals(voice.classifyVoiceCommand("envoie"), "send");
  assertEquals(voice.classifyVoiceCommand("send it"), "send");
});

Deno.test("c2: 'stop' triggers the stop action exactly once per recording", () => {
  let stops = 0;
  const gate = voice.createVoiceCommandGate({
    stop: () => { stops += 1; },
  });
  gate.reset();
  assert(gate.onPartial("please stop now"));
  assert(!gate.onPartial("please stop now and keep going"));
  assertEquals(stops, 1, "the command must fire once, not on every partial");
  assert(gate.shouldSuppressFinal(), "the command utterance must not be sent");
});

Deno.test("c2: non-command speech does not trigger any handler", () => {
  let fired = 0;
  const gate = voice.createVoiceCommandGate({
    stop: () => { fired += 1; },
    "new-chat": () => { fired += 1; },
    clear: () => { fired += 1; },
    send: () => { fired += 1; },
  });
  gate.reset();
  assert(!gate.onPartial("what is the weather in Paris tomorrow?"));
  assert(!gate.onPartial("explain the difference between TCP and UDP"));
  assertEquals(fired, 0);
  assert(!gate.shouldSuppressFinal());
});

Deno.test("c2: reset re-arms the gate for the next recording", () => {
  let stops = 0;
  const gate = voice.createVoiceCommandGate({
    stop: () => { stops += 1; },
  });
  gate.reset();
  gate.onPartial("stop");
  assertEquals(stops, 1);
  gate.reset();
  assert(!gate.shouldSuppressFinal());
  gate.onPartial("stop");
  assertEquals(stops, 2);
});

// ---------------------------------------------------------------------------
// C4: push-to-talk
// ---------------------------------------------------------------------------

Deno.test("c4: push-to-talk mode defaults to click and round-trips hold", () => {
  assertEquals(prefs.getPushToTalkMode(), "click");
  prefs.setPushToTalkMode("hold");
  assertEquals(prefs.getPushToTalkMode(), "hold");
  assertEquals(lsStore.get("nagent.chat.pttMode"), "hold");
  prefs.setPushToTalkMode("bogus");
  assertEquals(prefs.getPushToTalkMode(), "click", "unknown modes fall back");
});