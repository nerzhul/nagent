import { assertEquals } from "jsr:@std/assert@1";

const {
  validateOutboxText,
  findOutboxItem,
  isEditing,
  beginOutboxEdit,
  cancelOutboxEdit,
  applyOutboxEdit,
} = await import(
  "../crates/nagent-server/src/static/chat/outbox-core.js"
);

Deno.test("validation trims and rejects empty text", () => {
  assertEquals(validateOutboxText("  hello  "), "hello");
  assertEquals(validateOutboxText("   "), null);
  assertEquals(validateOutboxText(""), null);
  assertEquals(validateOutboxText(null), null);
});

type Item = { id: string; text: string; editing?: boolean };

Deno.test("begin and cancel toggle the editing flag in place", () => {
  const items: Item[] = [{ id: "a", text: "one" }, { id: "b", text: "two" }];
  assertEquals(beginOutboxEdit(items, "a"), true);
  assertEquals(items[0].editing, true);
  assertEquals(isEditing(items), true);
  assertEquals(cancelOutboxEdit(items, "a"), true);
  assertEquals(items[0].editing, false);
  assertEquals(isEditing(items), false);
  assertEquals(beginOutboxEdit(items, "nope"), false);
  assertEquals(cancelOutboxEdit(items, "nope"), false);
});

Deno.test("applyOutboxEdit replaces text in place, position preserved", () => {
  const items: Item[] = [
    { id: "a", text: "one" },
    { id: "b", text: "two" },
    { id: "c", text: "three" },
  ];
  beginOutboxEdit(items, "b");
  assertEquals(applyOutboxEdit(items, "b", "  two point five  "), "saved");
  assertEquals(items[1].text, "two point five");
  assertEquals(items[1].editing, false);
  assertEquals(items.map((i) => i.id), ["a", "b", "c"]);
});

Deno.test("applyOutboxEdit reports race when the item is gone", () => {
  const items: Item[] = [{ id: "a", text: "one" }];
  beginOutboxEdit(items, "a");
  items.splice(0, 1);
  assertEquals(applyOutboxEdit(items, "a", "still here"), "race");
});

Deno.test("applyOutboxEdit reports invalid on empty text and keeps editing", () => {
  const items: Item[] = [{ id: "a", text: "one" }];
  beginOutboxEdit(items, "a");
  assertEquals(applyOutboxEdit(items, "a", "   "), "invalid");
  assertEquals(items[0].text, "one");
  assertEquals(items[0].editing, true);
});

Deno.test("isEditing gates the drain while any item is edited", () => {
  const items: Item[] = [{ id: "a", text: "one" }, { id: "b", text: "two" }];
  assertEquals(isEditing(items), false);
  beginOutboxEdit(items, "b");
  assertEquals(isEditing(items), true);
  cancelOutboxEdit(items, "b");
  assertEquals(isEditing(items), false);
});

Deno.test("findOutboxItem resolves by id", () => {
  const items = [{ id: "a", text: "one" }];
  assertEquals(findOutboxItem(items, "a")?.text, "one");
  assertEquals(findOutboxItem(items, "z"), null);
});