// Unit tests for the reasoning pill DOM transitions (plan
// 1797985400000 R4): auto-expand on the first live delta, re-open on
// every delta unless the user collapsed by hand, collapse-on-settle
// honouring the keep-expanded preference, and the settled reload
// markup. `chat/reasoning.js` only touches the DOM through
// `document.createElement` / `createElementNS` plus a handful of
// element properties, so a minimal stub is enough to run it under
// Deno.
//
// Run with: deno test scripts/verify-reasoning-pill.ts

import { assertEquals } from "jsr:@std/assert@1";

class FakeElement {
  tagName: string;
  children: FakeElement[] = [];
  attrs = new Map<string, string>();
  classes = new Set<string>();
  dataset: Record<string, string> = {};
  listeners = new Map<string, Array<() => void>>();
  className = "";
  hidden = false;
  tabIndex = -1;
  open = false;
  _textContent = "";

  constructor(tag: string) {
    this.tagName = tag;
  }

  get classList() {
    const classes = this.classes;
    return { add: (c: string) => classes.add(c) };
  }
  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
  }
  appendChild(child: FakeElement) {
    this.children.push(child);
    return child;
  }
  append(...children: FakeElement[]) {
    this.children.push(...children);
  }
  insertBefore(child: FakeElement, _ref: FakeElement | null) {
    this.children.unshift(child);
    return child;
  }
  get firstChild(): FakeElement | null {
    return this.children[0] ?? null;
  }
  addEventListener(type: string, fn: () => void) {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
  }
  dispatch(type: string) {
    for (const fn of this.listeners.get(type) ?? []) fn();
  }
  get textContent(): string {
    return this._textContent;
  }
  set textContent(value: string) {
    this._textContent = value;
  }
}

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
Object.defineProperty(globalThis, "document", {
  value: {
    createElement: (tag: string) => new FakeElement(tag),
    createElementNS: (_ns: string, tag: string) => new FakeElement(tag),
  },
  writable: true,
  configurable: true,
});

const { createLiveReasoningBlock, mountSettledReasoning } = await import(
  "../crates/nagent-server/src/static/chat/reasoning.js"
);

function summaryOf(details: FakeElement): FakeElement {
  return details.children[0];
}
function bodyOf(details: FakeElement): FakeElement {
  return details.children[1];
}
function labelOf(details: FakeElement): FakeElement {
  return summaryOf(details).children[1];
}

Deno.test("the live pill starts collapsed and marked live", () => {
  const block = createLiveReasoningBlock(Date.now());
  const details = block.el;
  assertEquals(details.open, false);
  assertEquals(details.dataset.live, "true");
  assertEquals(labelOf(details).textContent, "Thinking…");
});

Deno.test("the first live delta auto-expands the pill", () => {
  const block = createLiveReasoningBlock(Date.now());
  block.append("Je vérifie la recette.");
  assertEquals(block.el.open, true);
  assertEquals(labelOf(block.el).textContent, "Je vérifie la recette.");
  assertEquals(bodyOf(block.el).textContent, "Je vérifie la recette.");
});

Deno.test("a user collapse sticks across later deltas", () => {
  const block = createLiveReasoningBlock(Date.now());
  block.append("premier fragment");
  summaryOf(block.el).dispatch("click");
  block.el.open = false;
  block.append(" — puis un second");
  assertEquals(block.el.open, false, "a hand collapse must not be re-opened");
  block.finish();
  assertEquals(
    bodyOf(block.el).textContent,
    "premier fragment — puis un second",
    "the text keeps accumulating while collapsed and renders at finish",
  );
});

Deno.test("settle collapses the pill and relabels it", () => {
  storage.clear();
  const block = createLiveReasoningBlock(Date.now());
  block.append("trace");
  assertEquals(block.el.open, true);
  block.settle();
  assertEquals(block.el.open, false);
  assertEquals(block.el.dataset.live, "false");
  assertEquals(labelOf(block.el).textContent, "Reasoning");
});

Deno.test("settle keeps the pill open with the keep-expanded preference", () => {
  storage.clear();
  storage.set("nagent.chat.reasoningExpand", "1");
  const block = createLiveReasoningBlock(Date.now());
  block.append("trace");
  block.settle();
  assertEquals(block.el.open, true);
  storage.clear();
});

Deno.test("finish renders the full trace and settles collapsed", () => {
  const block = createLiveReasoningBlock(Date.now());
  block.append("fragment un ");
  block.append("fragment deux");
  block.finish();
  assertEquals(block.el.dataset.live, "false");
  assertEquals(
    bodyOf(block.el).textContent,
    "fragment un fragment deux",
  );
  assertEquals(
    block.isOpen(),
    false,
    "settle collapses the pill unless the keep-expanded preference is on",
  );
});

Deno.test("mountSettledReasoning inserts the settled pill first", () => {
  const host = new FakeElement("div");
  host.append(new FakeElement("p"));
  const details = mountSettledReasoning(host, "La réponse complète.", 9_000);
  assertEquals(host.firstChild, details);
  assertEquals(details?.dataset.live, "false");
  assertEquals(labelOf(details!).textContent, "Thought for 9s");
  assertEquals(bodyOf(details!).textContent, "La réponse complète.");
});