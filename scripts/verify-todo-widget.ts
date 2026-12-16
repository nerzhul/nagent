// Unit tests for the chat todo surfaces (consolidated plan P1-1
// follow-up; docs/ui_features.md §4.2e): the header popover
// (`chat/todo-strip.js`), the live dispatch (`chat/tools.js`), the
// inline `TodoCard` extraction (`chat-messages-view.js`), the markup
// (`index.html`) and the CSS contract (`style.css`).
//
// `todo-strip.js` imports `/static/...` specifiers and exports
// nothing (pure side-effect wiring), so — following the
// `verify-chat-new-session.ts` precedent — the popover contract is
// pinned by static-source assertions while the pure extraction
// semantics (history fallback scan, card filter, badge/glyph math)
// are tested by verbatim mirrors. The Rust-side payload shape
// (`chat/messages.rs` todos_handler) is cross-checked against the
// client parsing so the two sides cannot drift silently.
//
// Run with: deno test --allow-read scripts/verify-todo-widget.ts

import { assert, assertEquals } from "jsr:@std/assert@1";

const readSrc = (p: string) =>
  Deno.readTextFile(new URL(p, import.meta.url));

const stripSrc = await readSrc("../crates/nagent-server/src/static/chat/todo-strip.js");
const toolsSrc = await readSrc("../crates/nagent-server/src/static/chat/tools.js");
const viewSrc = await readSrc("../crates/nagent-server/src/static/chat-messages-view.js");
const htmlSrc = await readSrc("../crates/nagent-server/src/static/index.html");
const cssSrc = await readSrc("../crates/nagent-server/src/static/style.css");
const messagesRsSrc = await readSrc("../crates/nagent-server/src/chat/messages.rs");

// ---- Popover hydration (todo-strip.js) ------------------------------------

Deno.test("todo-strip: hydrate reads the todos endpoint with a stale-response guard", () => {
  assert(
    /fetch\(`\/v1\/chat\/session\/\$\{requested\}\/todos`/.test(stripSrc),
    "hydrate must fetch /v1/chat/session/${sid}/todos",
  );
  assert(
    /credentials: "same-origin"/.test(stripSrc),
    "the todos fetch must be same-origin (cookie auth)",
  );
  assert(
    /sid !== requested/.test(stripSrc),
    "a session switch during the fetch must drop the stale response",
  );
  assert(
    /items = Array\.isArray\(data && data\.items\) \? data\.items : \[\];/.test(stripSrc) &&
      /progress = \(data && data\.progress\) \|\| ""/.test(stripSrc),
    "hydrate must read body.data.items / body.data.progress defensively",
  );
  // The popover is CSS-anchored under the button — no JS pixel math.
  assertEquals(
    /getBoundingClientRect/.test(stripSrc),
    false,
    "todo-strip.js must not position the popover with JS pixel math (CSS anchoring only)",
  );
});

Deno.test("todo-strip: badge, classes and popover title follow the done/total contract", () => {
  assert(
    /const done = items\.filter\(\(i\) => i\.status === "completed"\)\.length;/.test(stripSrc),
    "the done count must filter on status === completed",
  );
  assert(
    /badge\.textContent = `\$\{done\}\/\$\{items\.length\}`/.test(stripSrc),
    "the badge text must be `${done}/${items.length}`",
  );
  assert(
    /badge\.hidden = !\(sid && items\.length > 0\)/.test(stripSrc),
    "the badge must hide without a session or with an empty list",
  );
  assert(
    /classList\.toggle\("has-items", Boolean\(sid\) && items\.length > 0\)/.test(stripSrc),
    "the has-items accent class must toggle on the same condition",
  );
  assert(
    /title\.textContent = `Todo \$\{done\}\/\$\{items\.length\}`/.test(stripSrc),
    "the popover title must read `Todo N/M`",
  );
});

Deno.test("todo-strip: rows carry status glyphs and the empty state", () => {
  assert(
    /item\.status === "completed" \? "✓" : item\.status === "in_progress" \? "▶" : "·"/.test(
      stripSrc,
    ),
    "the glyph mapping must be completed=✓, in_progress=▶, pending=·",
  );
  assert(
    /li\.classList\.add\("is-done"\)/.test(stripSrc) &&
      /li\.classList\.add\("is-active"\)/.test(stripSrc),
    "rows must carry the is-done / is-active status classes",
  );
  assert(
    /"chat-todo-strip-item is-empty"/.test(stripSrc) &&
      /"No todo list in this session yet\."/.test(stripSrc),
    "an empty list must render the italic empty-state row",
  );
});

Deno.test("todo-strip: event wiring (live update, session switch, mount, Escape, outside click)", () => {
  assert(
    /document\.addEventListener\("nagent:todo-updated"/.test(stripSrc) &&
      /!Array\.isArray\(detail\.items\)/.test(stripSrc),
    "the live listener must reject details without an items array",
  );
  assert(
    /document\.addEventListener\("nagent:session-switch"/.test(stripSrc) &&
      /ev\?\.detail\?\.id/.test(stripSrc),
    "the session-switch listener must read detail.id",
  );
  assert(
    /window\.addEventListener\("app-shell-mounted"/.test(stripSrc),
    "the popover must hydrate once the shell is mounted",
  );
  assert(
    /ev\.key === "Escape"/.test(stripSrc) && /closePop\(\)/.test(stripSrc),
    "Escape must close the popover",
  );
  assert(
    /pop\.contains\(ev\.target\) \|\| \(btn && btn\.contains\(ev\.target\)\)/.test(stripSrc),
    "clicks inside the popover or on the button must not close it via the outside-click handler",
  );
  assert(
    /setAttribute\("aria-expanded", "true"\)/.test(stripSrc) &&
      /setAttribute\("aria-expanded", "false"\)/.test(stripSrc),
    "aria-expanded must track the popover state",
  );
  assert(
    /if \(sid && !items\.length\) void hydrate\(\);/.test(stripSrc),
    "a growing message history while items are empty must re-hydrate (server-restart resilience)",
  );
});

// ---- History fallback (verbatim mirror of lastTodoFromHistory) -------------
//
// The fallback scans the persisted message records for the LAST
// successful `todo_write` result so the popover survives a server
// restart (the in-memory TodoStore is empty again). Mirror of
// todo-strip.js `lastTodoFromHistory`.

interface ToolResultEntry {
  name?: string;
  ok?: boolean;
  content?: string;
}
interface MessageRecord {
  tool_results?: Record<string, ToolResultEntry>;
}

function lastTodoFromHistoryMirror(records: MessageRecord[]): {
  items: { content: string; status: string; priority: string }[];
  progress?: string;
} | null {
  let found: {
    items: { content: string; status: string; priority: string }[];
    progress?: string;
  } | null = null;
  for (const rec of records) {
    const results = rec && rec.tool_results;
    if (!results) continue;
    for (const key of Object.keys(results)) {
      const entry = results[key];
      if (!entry || entry.name !== "todo_write" || entry.ok !== true) continue;
      try {
        const parsed = JSON.parse(entry.content || "");
        const data = parsed && parsed.data;
        if (data && Array.isArray(data.items) && data.items.length > 0) {
          found = data;
        }
      } catch (_e) {}
    }
  }
  return found;
}

Deno.test("todo-strip: history fallback keeps the last successful non-empty todo_write", () => {
  const todo = (items: unknown[], progress: string) =>
    JSON.stringify({ ok: true, data: { items, progress } });
  const records: MessageRecord[] = [
    { tool_results: { c1: { name: "todo_write", ok: false, content: "boom" } } },
    { tool_results: { c2: { name: "todo_write", ok: true, content: todo([], "0/0 completed") } } },
    {
      tool_results: {
        c3: {
          name: "todo_write",
          ok: true,
          content: todo([{ content: "old", status: "pending", priority: "high" }], "0/1 completed"),
        },
      },
    },
    { tool_results: { c4: { name: "other_tool", ok: true, content: todo([{ content: "x" }], "") } } },
    {
      tool_results: {
        c5: {
          name: "todo_write",
          ok: true,
          content: todo([{ content: "new", status: "completed", priority: "high" }], "1/1 completed"),
        },
      },
    },
    { tool_results: { c6: { name: "todo_write", ok: true, content: "{broken json" } } },
  ];
  const found = lastTodoFromHistoryMirror(records);
  assert(found, "a valid later entry must win over earlier ones");
  assertEquals(found.items.length, 1);
  assertEquals(found.items[0].content, "new");
  assertEquals(found.progress, "1/1 completed");
});

Deno.test("todo-strip: history fallback returns null and never throws on garbage", () => {
  assertEquals(lastTodoFromHistoryMirror([]), null);
  assertEquals(lastTodoFromHistoryMirror([{ tool_results: undefined } as MessageRecord]), null);
  assertEquals(
    lastTodoFromHistoryMirror([
      { tool_results: { c: { name: "todo_write", ok: true, content: "not json" } } },
      { tool_results: { c: { name: "todo_write", ok: true, content: JSON.stringify({ data: {} }) } } },
      { tool_results: { c: { name: "todo_write", ok: true, content: JSON.stringify({ data: { items: [] } }) } } },
    ]),
    null,
    "failed parses, missing data and empty item lists must all yield null",
  );
});

// ---- Live dispatch (chat/tools.js) -----------------------------------------

Deno.test("tools.js: the todo branch dispatches nagent:todo-updated only for successful todo_write", () => {
  assert(
    /if \(ok && name === "todo_write"\) \{/.test(toolsSrc),
    "the dispatch must be gated on ok && name === todo_write",
  );
  assert(
    /document\.dispatchEvent\(new CustomEvent\("nagent:todo-updated"/.test(toolsSrc),
    "the live update must go through the nagent:todo-updated document event",
  );
  assert(
    /if \(data && Array\.isArray\(data\.items\)\)/.test(toolsSrc),
    "the parsed payload must carry an items array before dispatching",
  );
  assert(
    /detail: \{ items: data\.items, progress: data\.progress \|\| "" \}/.test(toolsSrc),
    "the event detail must default progress to an empty string",
  );
});

Deno.test("tools.js: tool results persist name/ok/content into the message record", () => {
  // The record shape is what the history fallback and the inline
  // TodoCard consume after a reload.
  assert(
    /function syncToolResultToRecord\(toolCallId, patch\)/.test(toolsSrc) &&
      /rec\.tool_results\[toolCallId\] = \{ \.\.\.\(rec\.tool_results\[toolCallId\] \|\| \{\}\), \.\.\.patch \};/.test(
        toolsSrc,
      ),
    "syncToolResultToRecord must merge the patch into rec.tool_results[toolCallId]",
  );
  assert(
    /name: name \|\| ""/.test(toolsSrc) &&
      /ok: ok === true/.test(toolsSrc) &&
      /content: content == null \? "" : String\(content\)/.test(toolsSrc),
    "the persisted patch must carry name, ok (strictly boolean) and content (stringified)",
  );
});

// ---- Inline cards (chat-messages-view.js) ----------------------------------

Deno.test("messages-view: todoWidgets keeps only approved non-empty todo_write results", () => {
  assert(
    /if \(e\.name === "todo_write" && e\.state === "approved"\) \{/.test(viewSrc),
    "the card filter must require the approved state (a denied call must not render)",
  );
  assert(
    /Array\.isArray\(data\.items\) && data\.items\.length > 0/.test(viewSrc),
    "the card filter must require a non-empty items array",
  );
  assert(
    /catch \(_e\) \{\}/.test(viewSrc),
    "a malformed persisted payload must not throw during render",
  );
  assert(
    /<TodoCard v-for="\(w, i\) in todoWidgets\(m\)"/.test(viewSrc),
    "the bubble template must render one TodoCard per extracted widget",
  );
});

Deno.test("messages-view: TodoCard header and glyphs stay in sync with the popover", () => {
  assert(
    /\{\{ data\.progress \|\| "Todo" \}\}/.test(viewSrc),
    "the card head must show data.progress with a Todo fallback",
  );
  assert(
    /:class="\{ 'is-done': item\.status === 'completed', 'is-active': item\.status === 'in_progress' \}"/
      .test(viewSrc),
    "the card items must carry the same is-done / is-active classes as the popover rows",
  );
  // The glyph ternary must be byte-identical in both surfaces so the
  // two renderers can never drift apart.
  const ternary =
    /item\.status === "completed" \? "✓" : item\.status === "in_progress" \? "▶" : "·"/;
  assert(ternary.test(viewSrc), "the card template must use the shared glyph ternary");
  assert(ternary.test(stripSrc), "the popover rows must use the shared glyph ternary");
});

// Verbatim mirror of todoWidgets() for the extraction semantics.
function todoWidgetsMirror(entries: { name: string; state: string; result: string }[]) {
  const out: { data: { items: unknown[]; progress?: string } }[] = [];
  for (const e of entries) {
    if (e.name === "todo_write" && e.state === "approved") {
      try {
        const parsed = JSON.parse(e.result);
        const data = parsed && parsed.data;
        if (data && Array.isArray(data.items) && data.items.length > 0) {
          out.push({ data });
        }
      } catch (_e) {}
    }
  }
  return out;
}

Deno.test("messages-view: the mirror filter accepts approved payloads and rejects the rest", () => {
  const good = JSON.stringify({
    ok: true,
    data: { items: [{ content: "a", status: "pending", priority: "low" }], progress: "0/1 completed" },
  });
  const widgets = todoWidgetsMirror([
    { name: "todo_write", state: "approved", result: good },
    { name: "todo_write", state: "pending", result: good },
    { name: "todo_write", state: "denied", result: good },
    { name: "todo_write", state: "approved", result: "{broken" },
    { name: "todo_write", state: "approved", result: JSON.stringify({ data: { items: [] } }) },
    { name: "get_weather", state: "approved", result: good },
  ]);
  assertEquals(widgets.length, 1, "only the approved non-empty todo_write survives");
  assertEquals((widgets[0].data.items as unknown[]).length, 1);
});

// ---- Server payload cross-check (chat/messages.rs) --------------------------

Deno.test("server: the todos endpoint envelope matches the client parsing", () => {
  // todos_handler answers {data: {items, progress}} with the
  // "N/M completed" progress line — exactly what hydrate() reads.
  assert(
    /"data": \{ "items": items, "progress": progress \}/.test(messagesRsSrc),
    "todos_handler must wrap the payload in {data: {items, progress}}",
  );
  assert(
    /format!\("\{completed\}\/\{\} completed", items\.len\(\)\)/.test(messagesRsSrc),
    "the server progress line must use the N/M completed format",
  );
  assert(
    /verify_session\(user\.id, session_id\)/.test(messagesRsSrc),
    "the todos endpoint must verify the (user, session) binding",
  );
});

// ---- Markup (index.html) ----------------------------------------------------

Deno.test("index.html: the popover markup carries the a11y wiring and hidden defaults", () => {
  assert(
    /id="chat-todo-btn"[\s\S]{0,200}aria-haspopup="dialog" aria-expanded="false" aria-controls="chat-todo-pop"/
      .test(htmlSrc),
    "the button must declare the dialog relationship and start collapsed",
  );
  assert(
    /<span id="chat-todo-btn-badge" class="chat-todo-btn-badge" hidden><\/span>/.test(htmlSrc),
    "the badge must start hidden",
  );
  assert(
    /<div id="chat-todo-pop" class="chat-todo-pop" hidden>/.test(htmlSrc),
    "the popover must start hidden",
  );
  assert(
    /id="chat-todo-pop-title"[\s\S]*id="chat-todo-pop-progress"[\s\S]*id="chat-todo-pop-list"/
      .test(htmlSrc),
    "the popover must expose the title, progress and list nodes the renderer fills",
  );
  assert(
    /class="chat-todo-anchor"/.test(htmlSrc),
    "button + popover must share a positioning anchor (CSS-anchored popover)",
  );
  assert(
    /src="\/static\/chat\/todo-strip\.js"/.test(htmlSrc),
    "todo-strip.js must be loaded",
  );
});

// ---- CSS contract (style.css) -----------------------------------------------

Deno.test("style.css: todo selectors exist with the anchoring and hidden contracts", () => {
  for (const selector of [
    "#chat-todo-btn {",
    ".chat-todo-btn-badge {",
    "#chat-todo-btn.has-items {",
    ".chat-todo-anchor {",
    ".chat-todo-pop {",
    ".chat-todo-pop-head {",
    ".chat-todo-strip-title {",
    ".chat-todo-strip-progress {",
    ".chat-todo-strip-list {",
    ".chat-todo-strip-item {",
    ".chat-todo-strip-item.is-empty {",
    ".chat-todo-strip-item.is-done {",
    ".chat-todo-strip-glyph {",
    ".chat-todo-card {",
    ".chat-todo-card-head {",
    ".chat-todo-card-item.is-done {",
    ".chat-todo-card-glyph {",
  ]) {
    assert(cssSrc.includes(selector), `style.css must define ${selector}`);
  }
  assert(
    /\.chat-todo-anchor \{\s*position: relative;/.test(cssSrc),
    "the anchor must be a positioning context",
  );
  assert(
    /\.chat-todo-pop \{\s*position: absolute;\s*top: calc\(100% \+ 6px\);/.test(cssSrc),
    "the popover must anchor under the button in CSS (no JS pixel math)",
  );
  assert(
    /\.chat-todo-btn-badge\[hidden\] \{\s*display: none;\s*\}/.test(cssSrc),
    "the [hidden] badge must stay hidden (specificity guard)",
  );
  assert(
    /\.chat-todo-strip-item\.is-done \{[\s\S]*?text-decoration: line-through;/.test(cssSrc),
    "completed rows must be struck through",
  );
  assert(
    /\.chat-todo-card-item\.is-done \{[\s\S]*?text-decoration: line-through;/.test(cssSrc),
    "completed card items must be struck through too",
  );
  // Brace balance guard (a stray brace silently drops every rule after
  // it in Blink — the .slash-menu incident).
  const open = (cssSrc.match(/\{/g) ?? []).length;
  const close = (cssSrc.match(/\}/g) ?? []).length;
  assertEquals(open, close, "style.css braces must stay balanced");
});