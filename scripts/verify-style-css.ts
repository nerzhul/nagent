// Guard for `style.css` structural integrity (consolidated plan §2.1
// H2 follow-up). A stray `}` once sat between `.tasks-sandbox-actions`
// and `.slash-menu`; Blink's parser silently dropped the following
// rule, so the slash menu lost `position: fixed` and rendered as an
// unpositioned in-flow list. The checks here are deliberately
// dependency-free: brace balance plus presence of the selector blocks
// the composer menus and chips rely on.
//
// Run with: deno test --allow-read scripts/verify-style-css.ts

import { assert, assertEquals } from "jsr:@std/assert@1";

const css = await Deno.readTextFile(
  new URL(
    "../crates/nagent-server/src/static/style.css",
    import.meta.url,
  ).pathname,
);

Deno.test("style.css braces are balanced", () => {
  let depth = 0;
  let minDepth = 0;
  for (const ch of css) {
    if (ch === "{") depth += 1;
    else if (ch === "}") {
      depth -= 1;
      if (depth < minDepth) minDepth = depth;
    }
  }
  assertEquals(depth, 0, "unbalanced braces at end of file");
  assertEquals(minDepth, 0, "a closing brace appears before its opener");
});

Deno.test("no doubled top-level closing braces", () => {
  // The stray-brace bug produced a `}\n}` sequence at column 0 that
  // swallowed the next rule in Blink. Legitimate nesting never puts
  // two bare `}` on consecutive lines at column 0.
  assert(
    !/^\}\n\}/m.test(css),
    "found two consecutive column-0 closing braces",
  );
});

Deno.test("composer menu and chip selectors are present", () => {
  for (const selector of [
    ".slash-menu {",
    ".mention-menu {",
    ".chat-mention-chips {",
    ".chat-mention-chip {",
    ".chat-mention-chip-remove {",
  ]) {
    assert(css.includes(selector), `missing selector block: ${selector}`);
  }
});

Deno.test("the mention menu is fixed-positioned", () => {
  const start = css.indexOf(".mention-menu {");
  assert(start >= 0);
  const block = css.slice(start, css.indexOf("}", start));
  assert(block.includes("position: fixed"), ".mention-menu must be fixed");
  assert(block.includes("z-index: 1000"), ".mention-menu needs the top z-index");
});