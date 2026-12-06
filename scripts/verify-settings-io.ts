import {
  ALLOWED_LS_KEYS,
  EXPORT_KIND,
  EXPORT_VERSION,
  buildExportPayload,
  importSummary,
  normalisePreferences,
  parseImportFile,
  sanitiseBlueprintEntry,
  sanitiseIntegrations,
  sanitiseTaskEntry,
} from "../crates/nagent-server/src/static/settings-io-core.js";

function assert(cond: unknown, msg = "condition is falsy"): asserts cond {
  if (!cond) throw new Error(`assert failed: ${msg}`);
}
function assertEq<T>(a: T, b: T, msg = "values differ"): void {
  const sa = JSON.stringify(a);
  const sb = JSON.stringify(b);
  if (sa !== sb) throw new Error(`assertEq failed: ${sa} !== ${sb} (${msg})`);
}
function assertThrows(fn: () => unknown, msgPart: string): void {
  try {
    fn();
  } catch (e) {
    const m = String((e as Error).message || e);
    if (m.includes(msgPart)) return;
    throw new Error(`threw, but message "${m}" does not contain "${msgPart}"`);
  }
  throw new Error("expected a throw, got none");
}

function stubLocalStorage(initial: Record<string, string> = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k: string) => (map.has(k) ? map.get(k)! : null),
    setItem: (k: string, v: string) => void map.set(k, String(v)),
    removeItem: (k: string) => void map.delete(k),
  };
}

Deno.test("export payload carries only allow-listed localStorage keys", () => {
  const ls = stubLocalStorage({
    "nagent.chat.system": "be concise",
    "nagent.chat.temperature": "0.3",
    "nagent.chat.location": "48.85,2.35",
    "nagent.chat.serverSessionId": "secret-session-id",
    "nagent.chat.sessions": "[]",
    "unrelated.key": "x",
  });
  const payload = buildExportPayload(
    {
      preferences: { share_location_enabled: true, temperature: 0.3 },
      localStorage: ls as unknown as Storage,
      blueprints: [],
      tasks: [],
    },
    new Date("2026-03-01T10:00:00Z"),
  );
  assertEq(payload.app, "nagent");
  assertEq(payload.kind, EXPORT_KIND);
  assertEq(payload.version, EXPORT_VERSION);
  assertEq(payload.exported_at, "2026-03-01T10:00:00.000Z");
  assertEq(Object.keys(payload.localStorage).sort(), [
    "nagent.chat.system",
    "nagent.chat.temperature",
  ]);
  assertEq(payload.preferences.share_location_enabled, true);
  assertEq(payload.preferences.share_timezone_enabled, false);
  assertEq(payload.preferences.temperature, 0.3);
  assertEq(payload.preferences.reply_language, null);
});

Deno.test("round-trip: export then import reproduces the same state", () => {
  const ls = stubLocalStorage({
    "nagent.chat.system": "You are an SRE copilot.",
    "nagent.chat.model": "qwen2.5:14b",
    "nagent.chat.replyLanguage": "fr",
  });
  const payload = buildExportPayload(
    {
      preferences: {
        share_location_enabled: false,
        share_timezone_enabled: true,
        reply_language: "fr",
        additional_instructions: "You are an SRE copilot.",
        temperature: 0.2,
        memory_enabled: true,
      },
      integrations: {
        caldav: { url: "https://dav.example.com", username: "alice", password: "s3cret" },
        "Bad Service!": { token: "dropped" },
        github: { access_token: "ghp_x" },
      },
      localStorage: ls as unknown as Storage,
      blueprints: [
        { name: "review-pr", description: "PR review", graph: { nodes: [], edges: [] } },
        { name: "Bad Name!", graph: { nodes: [] } },
        { name: "nograph" },
      ],
      tasks: [
        { name: "nightly", blueprint: "review-pr" },
        { name: "bad task!", blueprint: "review-pr" },
        { name: "orphan", blueprint: "Nope!" },
      ],
    },
    new Date("2026-03-01T10:00:00Z"),
  );
  assertEq(payload.blueprints.length, 1);
  assertEq(payload.blueprints[0].name, "review-pr");
  assertEq(payload.tasks.length, 1);
  assertEq(payload.tasks[0], { name: "nightly", blueprint: "review-pr" });
  // Integrations survive the round-trip (password-gated migration
  // path), invalid service ids are dropped.
  assertEq(payload.integrations, {
    caldav: { url: "https://dav.example.com", username: "alice", password: "s3cret" },
    github: { access_token: "ghp_x" },
  });
  const parsed = parseImportFile(JSON.stringify(payload));
  assertEq(parsed.preferences, payload.preferences);
  assertEq(parsed.integrations, payload.integrations);
  assertEq(parsed.localStorage, payload.localStorage);
  assertEq(parsed.blueprints, payload.blueprints);
  assertEq(parsed.tasks, payload.tasks);
});

Deno.test("parseImportFile rejects non-export JSON", () => {
  assertThrows(() => parseImportFile("not json"), "not valid JSON");
  assertThrows(() => parseImportFile("[1,2]"), "not a JSON object");
  assertThrows(() => parseImportFile(JSON.stringify({ kind: "other", version: 1 })), "bad kind");
  assertThrows(
    () => parseImportFile(JSON.stringify({ kind: EXPORT_KIND, version: 99 })),
    "unsupported export version",
  );
});

Deno.test("parseImportFile strips non-allow-listed localStorage keys", () => {
  const parsed = parseImportFile(JSON.stringify({
    kind: EXPORT_KIND,
    version: EXPORT_VERSION,
    localStorage: {
      "nagent.chat.system": "x",
      "nagent.chat.serverSessionId": "must-not-pass",
      "nagent.chat.location": "48.85,2.35",
      "evil": "y",
      "nagent.chat.temperature": 123,
    },
  }));
  assertEq(parsed.localStorage, { "nagent.chat.system": "x" });
});

Deno.test("normalisePreferences coerces types", () => {
  const p = normalisePreferences({
    share_location_enabled: 1,
    share_timezone_enabled: true,
    reply_language: "  ",
    additional_instructions: "hi",
    temperature: "0.5",
    memory_enabled: true,
  });
  assertEq(p.share_location_enabled, false);
  assertEq(p.share_timezone_enabled, true);
  assertEq(p.reply_language, null);
  assertEq(p.additional_instructions, "hi");
  assertEq(p.temperature, null);
  assertEq(p.memory_enabled, true);
});

Deno.test("sanitiseBlueprintEntry enforces the slug and graph contracts", () => {
  assertEq(sanitiseBlueprintEntry({ name: "a", graph: { nodes: [] } })?.name, "a");
  assertEq(sanitiseBlueprintEntry({ name: "-bad", graph: {} }), null);
  assertEq(sanitiseBlueprintEntry({ name: "x".repeat(42), graph: {} }), null);
  assertEq(sanitiseBlueprintEntry({ name: "ok", graph: null }), null);
  assertEq(sanitiseBlueprintEntry({ name: "ok", graph: "str" }), null);
  assertEq(sanitiseBlueprintEntry(null), null);
  assertEq(sanitiseBlueprintEntry({ name: "big", graph: { pad: "x".repeat(262145) } }), null);
  const desc = sanitiseBlueprintEntry({
    name: "ok",
    graph: {},
    description: "d".repeat(600),
  });
  assertEq(desc?.description.length, 512);
});

Deno.test("sanitiseTaskEntry enforces the slug contract on name and blueprint", () => {
  assertEq(
    sanitiseTaskEntry({ name: "nightly", blueprint: "review-pr" }),
    { name: "nightly", blueprint: "review-pr" },
  );
  assertEq(sanitiseTaskEntry({ name: "Bad!", blueprint: "review-pr" }), null);
  assertEq(sanitiseTaskEntry({ name: "ok", blueprint: "-bad" }), null);
  assertEq(sanitiseTaskEntry(null), null);
});

Deno.test("importSummary mentions the file and warns about credentials when integrations are present", () => {
  const parsed = parseImportFile(JSON.stringify({
    kind: EXPORT_KIND,
    version: EXPORT_VERSION,
    localStorage: { "nagent.chat.system": "x" },
    integrations: { caldav: { password: "s3cret" } },
    blueprints: [{ name: "a", graph: { nodes: [] } }],
    tasks: [{ name: "t", blueprint: "a" }],
  }));
  const s = importSummary(parsed, "backup.json");
  assertEq(s.lsCount, 1);
  assertEq(s.integrationCount, 1);
  assertEq(s.blueprintCount, 1);
  assertEq(s.taskCount, 1);
  assert(s.text.includes("backup.json"), "summary names the file");
  assert(s.text.includes("clear text"), "summary warns the file carries credentials in clear text");
  assert(s.text.includes("re-encrypted"), "summary says credentials are re-encrypted on import");
  // Without integrations there is no credential warning.
  const plain = importSummary(
    parseImportFile(JSON.stringify({
      kind: EXPORT_KIND,
      version: EXPORT_VERSION,
      localStorage: {},
      blueprints: [],
      tasks: [],
    })),
    "empty.json",
  );
  assert(!plain.text.includes("clear text"), "no credential warning without integrations");
});

Deno.test("sanitiseIntegrations enforces the slug contract and value cap", () => {
  assertEq(sanitiseIntegrations(null), {});
  assertEq(sanitiseIntegrations([]), {});
  assertEq(sanitiseIntegrations({ "Bad Id": { a: "b" } }), {});
  assertEq(sanitiseIntegrations({ ok: { "bad field": "x", good: "y" } }), { ok: { good: "y" } });
  assertEq(sanitiseIntegrations({ ok: { v: 42 } }), {});
  assertEq(sanitiseIntegrations({ ok: { v: "x".repeat(70000) } }), {});
  assertEq(sanitiseIntegrations({ ok: {} }), {});
  assertEq(
    sanitiseIntegrations({ caldav: { password: "p", url: "u" } }),
    { caldav: { password: "p", url: "u" } },
  );
});

Deno.test("parseImportFile drops malformed integrations sections", () => {
  const parsed = parseImportFile(JSON.stringify({
    kind: EXPORT_KIND,
    version: EXPORT_VERSION,
    integrations: {
      caldav: { password: "ok", "bad key!": "dropped", num: 5 },
      "nope space": { password: "dropped" },
      empty: {},
    },
  }));
  assertEq(parsed.integrations, { caldav: { password: "ok" } });
});

Deno.test("ALLOWED_LS_KEYS never includes credentials or precise location", () => {
  for (const k of ALLOWED_LS_KEYS) {
    assert(!k.includes("serverSessionId"), k);
    assert(k !== "nagent.chat.location", k);
    assert(!k.includes("token") && !k.includes("password") && !k.includes("secret"), k);
  }
});
