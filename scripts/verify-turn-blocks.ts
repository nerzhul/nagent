import { assertEquals } from "jsr:@std/assert@1";

function assert(cond: boolean, msg?: string) {
  if (!cond) throw new Error(msg ?? "assertion failed");
}

class FakeElement {
  tagName: string;
  children: FakeElement[] = [];
  parent: FakeElement | null = null;
  attrs = new Map<string, string>();
  classes = new Set<string>();
  dataset: Record<string, string> = {};
  className = "";
  hidden = false;
  connected = true;
  _turnBlocksEl?: FakeElement;
  _textBlockEl?: FakeElement;
  _roundText?: string;

  constructor(tag: string) {
    this.tagName = tag;
  }

  get classList() {
    const classes = this.classes;
    return { add: (c: string) => classes.add(c) };
  }
  get isConnected(): boolean {
    return this.connected;
  }
  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
  }
  appendChild(child: FakeElement) {
    child.parent = this;
    this.children.push(child);
    return child;
  }
  insertBefore(child: FakeElement, ref: FakeElement | null) {
    child.parent = this;
    if (ref == null) {
      this.children.unshift(child);
    } else {
      const idx = this.children.indexOf(ref);
      if (idx === -1) this.children.push(child);
      else this.children.splice(idx, 0, child);
    }
    return child;
  }
  remove() {
    if (this.parent) {
      const idx = this.parent.children.indexOf(this);
      if (idx !== -1) this.parent.children.splice(idx, 1);
      this.parent = null;
    }
    this.connected = false;
  }
  get firstChild(): FakeElement | null {
    return this.children[0] ?? null;
  }
}

Object.defineProperty(globalThis, "document", {
  value: {
    createElement: (tag: string) => new FakeElement(tag),
    createElementNS: (_ns: string, tag: string) => new FakeElement(tag),
  },
  writable: true,
  configurable: true,
});

const {
  ensureTurnBlocks,
  appendTurnChild,
  currentTextBlock,
  closeTextBlock,
} = await import(
  "../crates/nagent-server/src/static/chat/turn-blocks.js"
);

function bubble(): FakeElement {
  return new FakeElement("div");
}

Deno.test("ensureTurnBlocks creates the container once and is idempotent", () => {
  const el = bubble();
  const first = ensureTurnBlocks(el);
  assertEquals(first, el._turnBlocksEl);
  assertEquals(first.className, "turn-blocks");
  assertEquals(el.children.length, 1);
  const second = ensureTurnBlocks(el);
  assertEquals(second, first, "the same container must be reused");
  assertEquals(el.children.length, 1);
});

Deno.test("currentTextBlock reuses the open block within a round", () => {
  const el = bubble();
  ensureTurnBlocks(el);
  const block = currentTextBlock(el);
  assertEquals(block.className, "turn-block turn-block--text");
  assertEquals(block.parent, ensureTurnBlocks(el));
  const again = currentTextBlock(el);
  assertEquals(again, block, "the same round keeps one text block");
  assertEquals(ensureTurnBlocks(el).children.length, 1);
});

Deno.test("closeTextBlock opens a fresh block for the next round", () => {
  const el = bubble();
  ensureTurnBlocks(el);
  const first = currentTextBlock(el);
  closeTextBlock(el);
  const second = currentTextBlock(el);
  assert(second !== first);
  assertEquals(ensureTurnBlocks(el).children.length, 2);
});

Deno.test("appendTurnChild keeps arrival order next to the text blocks", () => {
  const el = bubble();
  ensureTurnBlocks(el);
  const text1 = currentTextBlock(el);
  text1._roundText = "narration round 1";

  closeTextBlock(el);
  const footer = new FakeElement("details");
  footer.className = "chat-message__tools-summary";
  appendTurnChild(el, footer);

  const text2 = currentTextBlock(el);
  text2._roundText = "narration round 2";
  closeTextBlock(el);
  const card = new FakeElement("div");
  card.className = "chat-approval-card";
  appendTurnChild(el, card);

  const blocks = ensureTurnBlocks(el);
  assertEquals(blocks.children.length, 4);
  assertEquals(blocks.children[0], text1);
  assertEquals(blocks.children[1], footer);
  assertEquals(blocks.children[2], text2);
  assertEquals(blocks.children[3], card);
  assertEquals(
    text1._roundText,
    "narration round 1",
    "closed round text must survive later rounds",
  );
});

Deno.test("a detached text block is replaced on the next round", () => {
  const el = bubble();
  ensureTurnBlocks(el);
  const first = currentTextBlock(el);
  first.connected = false;
  const next = currentTextBlock(el);
  assert(next !== first, "a disconnected block must not be reused");
  assertEquals(ensureTurnBlocks(el).children.length, 2);
});

Deno.test("the helpers tolerate a missing bubble", () => {
  assertEquals(ensureTurnBlocks(null), null);
  assertEquals(appendTurnChild(null, new FakeElement("div")), null);
  assertEquals(currentTextBlock(null), null);
  closeTextBlock(null);
});