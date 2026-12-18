// Guard for the X5 Settings → Memory browser (plan 1797586592010).
//
// Two layers of checks:
//
// 1. PURE LOGIC (`settings-memory-core.js`): the status→message-key
//    mapping, the list-parameter builder, the pager/status string,
//    the detail-content extraction, the row title/meta builders and
//    the export-filename parser. These carry the browser's
//    behavioural contract (redaction states, pagination, digest
//    gating) without any DOM.
//
// 2. WIRING CONTRACT (`index.html` + the static modules): every
//    element id the controller touches exists in the markup, the
//    i18n catalogs carry every `settings.memory.*` key the controller
//    references (en + fr), the nav carries the Memory section, the
//    controller renders with `textContent` only (no `innerHTML`),
//    and the new JS/HTML/CSS carry zero comments (AGENTS.md §4).
//
// Run with: deno test --allow-read scripts/verify-memory-browser.ts

import {
  PAGE_SIZE,
  browserErrorMessageKey,
  buildListParams,
  pagerStatus,
  detailContent,
  detailMetaParts,
  rowTitle,
  rowMeta,
  isDigestRow,
  exportFilename,
} from "../crates/nagent-server/src/static/settings-memory-core.js";

const STATIC = new URL(
  "../crates/nagent-server/src/static/",
  import.meta.url,
).pathname;

function assert(cond: unknown, msg = "condition is falsy"): asserts cond {
  if (!cond) throw new Error(`assert failed: ${msg}`);
}
function assertEq<T>(a: T, b: T, msg = "values differ"): void {
  const sa = JSON.stringify(a);
  const sb = JSON.stringify(b);
  if (sa !== sb) throw new Error(`assertEq failed: ${sa} !== ${sb} (${msg})`);
}

const LABELS = {
  originAutomatic: "automatic",
  originManual: "manual",
  session: "session",
  sourceUnavailable: "source session unavailable",
};

Deno.test("page size is the shared browser constant", () => {
  assertEq(PAGE_SIZE, 50);
});

Deno.test("error states map to safe message keys without echoing bodies", () => {
  assertEq(browserErrorMessageKey(401), "settings.memory.unavailable");
  assertEq(browserErrorMessageKey(404), "settings.memory.fetchError");
  assertEq(browserErrorMessageKey(409), "settings.memory.stale");
  // 422 is the credential-scan refusal: the redaction state.
  assertEq(browserErrorMessageKey(422), "settings.memory.redacted");
  assertEq(browserErrorMessageKey(503), "settings.memory.noKey");
  assertEq(browserErrorMessageKey(500), "settings.memory.fetchError");
});

Deno.test("list params carry the query, filters and pagination", () => {
  assertEq(buildListParams("personal", "", 0), "limit=50&offset=0");
  assertEq(
    buildListParams("personal", "  doctor  ", 50),
    "q=doctor&limit=50&offset=50",
  );
  const projects = buildListParams(
    "projects",
    "penicillin",
    100,
    "git:github.com/acme/app",
    "gotcha",
  );
  assert(projects.includes("q=penicillin"));
  assert(projects.includes("project_key=git%3Agithub.com%2Facme%2Fapp"));
  assert(projects.includes("kind=gotcha"));
  assert(projects.includes("limit=50"));
  assert(projects.includes("offset=100"));
  // The personal family never emits project filters.
  assert(!buildListParams("personal", "x", 0).includes("project_key"));
});

Deno.test("pager status is honest about the window", () => {
  assertEq(pagerStatus(0, 50, 120), "1–50 / 120");
  assertEq(pagerStatus(50, 50, 120), "51–100 / 120");
  assertEq(pagerStatus(100, 20, 120), "101–120 / 120");
  assertEq(pagerStatus(0, 0, 0), "0 / 0");
});

Deno.test("detail content exposes plaintext only for the opened row", () => {
  assertEq(
    detailContent({ value: "Dr Martin", notes: "cardiologist" }, "personal"),
    "Dr Martin\n\ncardiologist",
  );
  assertEq(detailContent({ value: "Dr Martin", notes: null }, "personal"), "Dr Martin");
  assertEq(
    detailContent({ content: "# digest" }, "projects"),
    "# digest",
  );
  assertEq(detailContent(null, "personal"), "");
  // The personal family never leaks the project content column.
  assertEq(detailContent({ content: "secret" }, "personal"), "");
});

Deno.test("detail meta carries provenance + digest origin badges", () => {
  const personal = detailMetaParts(
    { source_kind: "user_stated", tags: "medical", confidence: 0.9 },
    "personal",
    LABELS,
  );
  assertEq(personal, ["user_stated", "medical", "conf. 0.90"]);
  const automatic = detailMetaParts(
    { origin: "automatic", source_session_id: "abcdef0123456789", confidence: 1 },
    "projects",
    LABELS,
  );
  assertEq(automatic[0], "automatic");
  assert(automatic[1].includes("abcdef01"));
  const orphan = detailMetaParts(
    { origin: "manual", source_session_id: null, confidence: 1 },
    "projects",
    LABELS,
  );
  assertEq(orphan, ["manual", "source session unavailable", "conf. 1.00"]);
});

Deno.test("row titles and meta separate the two families", () => {
  assertEq(
    rowTitle({ subject: "doctor", predicate: "name" }, "personal"),
    "doctor · name",
  );
  assertEq(
    rowTitle({ project_label: "acme/app" }, "projects"),
    "acme/app",
  );
  assertEq(
    rowMeta({ source_kind: "llm_inferred", tags: "x" }, "personal", LABELS),
    "llm_inferred · x",
  );
  assertEq(
    rowMeta({ kind: "digest", origin: "automatic" }, "projects", LABELS),
    "digest · automatic",
  );
});

Deno.test("digest gating drives summarize + handoff visibility", () => {
  assertEq(isDigestRow({ kind: "digest" }), true);
  assertEq(isDigestRow({ kind: "fact" }), false);
  assertEq(isDigestRow(null), false);
});

Deno.test("export filename parses the disposition, with a safe fallback", () => {
  assertEq(
    exportFilename('attachment; filename="project-memories-ab12cd34.md"'),
    "project-memories-ab12cd34.md",
  );
  assertEq(exportFilename(""), "project-memories.md");
  assertEq(exportFilename(null), "project-memories.md");
});

async function readStatic(rel: string): Promise<string> {
  return await Deno.readTextFile(STATIC + rel);
}

Deno.test("index.html carries every element id the controller touches", async () => {
  const html = await readStatic("index.html");
  const controller = await readStatic("settings-memory.js");
  const ids = new Set<string>();
  for (
    const m of controller.matchAll(/\$\("([a-z0-9-]+)"\)/g)
  ) {
    ids.add(m[1]);
  }
  // Template-built ids (`memory-${family}-…`) resolved by hand.
  for (const family of ["personal", "projects"]) {
    for (
      const suffix of ["list", "pager", "status", "prev", "next", "refresh", "q"]
    ) {
      ids.add(`memory-${family}-${suffix}`);
    }
  }
  ids.delete("memory-detail"); // kept explicit below
  for (const id of ids) {
    assert(
      html.includes(`id="${id}"`),
      `index.html is missing id="${id}" referenced by settings-memory.js`,
    );
  }
  assert(html.includes(`id="memory-detail"`));
  assert(html.includes(`data-section-page="memory"`));
  assert(html.includes(`/static/settings-memory.js`));
});

Deno.test("i18n catalogs carry every settings.memory key the UI uses", async () => {
  const en = JSON.parse(await readStatic("i18n/en.json"));
  const fr = JSON.parse(await readStatic("i18n/fr.json"));
  const controller = await readStatic("settings-memory.js");
  const sessions = await readStatic("chat/sessions.js");
  const html = await readStatic("index.html");
  const nav = await readStatic("settings-nav-view.js");
  const keys = new Set<string>();
  for (const src of [controller, sessions]) {
    for (const m of src.matchAll(/t\("(settings\.[a-z0-9.]+)"/g)) {
      keys.add(m[1]);
    }
  }
  for (const m of html.matchAll(/data-i18n(?:-placeholder)?="(settings\.[a-z0-9.]+)"/g)) {
    keys.add(m[1]);
  }
  // The nav section key is referenced through a template literal in
  // settings-nav-view.js — assert it as an explicit contract key.
  keys.add("settings.section.memory");
  assert(nav.includes(`id: "memory"`), "settings-nav-view.js has no memory section");
  for (const key of keys) {
    assert(
      typeof en[key] === "string" && en[key].length > 0,
      `en.json is missing ${key}`,
    );
    assert(
      typeof fr[key] === "string" && fr[key].length > 0,
      `fr.json is missing ${key}`,
    );
  }
});

Deno.test("the controller renders with textContent only (no innerHTML)", async () => {
  const controller = await readStatic("settings-memory.js");
  const core = await readStatic("settings-memory-core.js");
  assert(
    !controller.includes("innerHTML"),
    "settings-memory.js uses innerHTML — memory plaintext must render via textContent",
  );
  assert(!core.includes("innerHTML"));
});

Deno.test("the new static files carry zero comments (AGENTS.md §4)", async () => {
  for (const rel of ["settings-memory.js", "settings-memory-core.js"]) {
    const src = await readStatic(rel);
    // Neither file contains any URL or `/*` sequence, so a bare
    // substring check is exact here — any `//` or `/*` is a comment.
    assert(
      !src.includes("/*") && !src.includes("//"),
      `${rel} carries a comment — JS files must have zero comments`,
    );
  }
});

Deno.test("the old privacy memory list is gone (single list owner)", async () => {
  const html = await readStatic("index.html");
  const location = await readStatic("chat/location.js");
  assert(
    !html.includes(`id="chat-memory-list"`),
    "index.html still carries the old privacy memory list",
  );
  assert(
    !location.includes("/api/memories"),
    "chat/location.js still fetches /api/memories — the browser is the only owner",
  );
  assert(
    html.includes(`id="chat-memory-browser-link"`),
    "the privacy section lost its link to the memory browser",
  );
});