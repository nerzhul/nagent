// Unit tests for the @-mention composer parser (consolidated plan
// §2.1 H2). `chat/mentions-core.js` is pure (no DOM, no Vue), so it
// imports directly under Deno. The fixtures mirror the Rust unit
// tests in `llm/proxy/mentions.rs` — client and server parsers must
// agree on what a mention is.
//
// Run with: deno test scripts/verify-chat-mentions.ts

import { assertEquals } from "jsr:@std/assert@1";

const {
  MENTION_KINDS,
  parseMentions,
  stripMention,
  currentMentionToken,
} = await import(
  "../crates/nagent-server/src/static/chat/mentions-core.js"
);

Deno.test("parses all five kinds", () => {
  const text =
    "look at @file:src/main.rs and @folder:src/api plus @url:https://x.dev/a and @doc:11111111-1111-1111-1111-111111111111 and @diff please";
  const m = parseMentions(text);
  assertEquals(m.length, 5);
  assertEquals(m[0].kind, "file");
  assertEquals(m[0].reference, "src/main.rs");
  assertEquals(m[1].kind, "folder");
  assertEquals(m[1].reference, "src/api");
  assertEquals(m[2].kind, "url");
  assertEquals(m[2].reference, "https://x.dev/a");
  assertEquals(m[3].kind, "doc");
  assertEquals(m[4].kind, "diff");
  assertEquals(m[4].reference, "");
});

Deno.test("kinds are case-insensitive", () => {
  const m = parseMentions("@FILE:a.rs @Diff");
  assertEquals(m.length, 2);
  assertEquals(m[0].kind, "file");
  assertEquals(m[1].kind, "diff");
});

Deno.test("email-like @ is not a mention", () => {
  assertEquals(parseMentions("mail me at user@diff.example.com ok"), []);
  assertEquals(parseMentions("@diff").length, 1);
});

Deno.test("@diff must stand alone", () => {
  assertEquals(parseMentions("@diffusion"), []);
  assertEquals(parseMentions("@diff.com"), []);
  assertEquals(parseMentions("run @diff now").length, 1);
  assertEquals(parseMentions("run @diff.").length, 1);
});

Deno.test("empty and malformed refs are dropped", () => {
  assertEquals(parseMentions("@file: @url: @doc:"), []);
  assertEquals(parseMentions("@file"), []);
  assertEquals(parseMentions("@file:"), []);
});

Deno.test("trailing punctuation is trimmed", () => {
  assertEquals(parseMentions("see @file:src/a.rs.")[0].reference, "src/a.rs");
  assertEquals(
    parseMentions("see @url:https://x.dev/a?b=1,")[0].reference,
    "https://x.dev/a?b=1",
  );
});

Deno.test("multiple mentions in one message", () => {
  const m = parseMentions("@file:a.rs then @file:b.rs");
  assertEquals(m.length, 2);
  assertEquals(m[1].reference, "b.rs");
});

Deno.test("spans cover the token without trailing punctuation", () => {
  const text = "see @file:src/a.rs. ok";
  const m = parseMentions(text);
  assertEquals(text.slice(m[0].start, m[0].end), "@file:src/a.rs");
});

Deno.test("stripMention removes the token and cleans the seam", () => {
  const text = "check @file:a.rs and @diff now";
  const m = parseMentions(text);
  assertEquals(stripMention(text, m[0]), "check and @diff now");
  assertEquals(stripMention(text, m[1]), "check @file:a.rs and now");
});

Deno.test("currentMentionToken detects a bare @ at the caret", () => {
  const input = { value: "hello @", selectionStart: 7 };
  assertEquals(currentMentionToken(input), { token: "", start: 6 });
});

Deno.test("currentMentionToken detects a partial kind", () => {
  const input = { value: "hello @fi", selectionStart: 9 };
  assertEquals(currentMentionToken(input), { token: "fi", start: 6 });
});

Deno.test("currentMentionToken stays closed while typing a path", () => {
  const input = { value: "@file:src/ma", selectionStart: 12 };
  assertEquals(currentMentionToken(input), null);
  const mid = { value: "see @file:a.rs", selectionStart: 13 };
  assertEquals(currentMentionToken(mid), null);
});

Deno.test("MENTION_KINDS exposes the five picker entries", () => {
  assertEquals(
    MENTION_KINDS.map((k) => k.kind),
    ["file", "folder", "url", "diff", "doc"],
  );
});