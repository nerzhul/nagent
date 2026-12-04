export const EXPORT_KIND = "nagent-settings-export";
// Version 3 replaces the `prompts` section with `blueprints` + `tasks`
// (the saved-prompts system was removed). Version 2 added the
// `integrations` section (vault fields decrypted server-side behind a
// password re-check). Version 1 never shipped.
export const EXPORT_VERSION = 3;
export const EXPORT_APP = "nagent";

export const ALLOWED_LS_KEYS = [
  "nagent.chat.locationEnabled",
  "nagent.chat.timezoneEnabled",
  "nagent.chat.replyLanguage",
  "nagent.chat.memoryEnabled",
  "nagent.chat.system",
  "nagent.chat.temperature",
  "nagent.chat.model",
];

const SLUG_RE = /^[a-z0-9][a-z0-9-_]{0,40}$/;
const MAX_GRAPH_CHARS = 262144;
const MAX_DESCRIPTION_CHARS = 512;
const INTEGRATION_KEY_RE = /^[a-z0-9][a-z0-9_-]{0,40}$/;
const MAX_FIELD_VALUE_CHARS = 65536;

// Normalise the `integrations` section of an export/import file:
// `{ service_id: { field_key: "plaintext" } }`. Keys are validated
// against a strict slug regex and values are length-capped, so a
// hand-crafted import file cannot smuggle arbitrary structure into
// the vault upsert. Secrets are expected here — the export is the
// password-gated migration path, the import re-encrypts into this
// instance's vault via PUT /api/integrations/:id/credentials.
export function sanitiseIntegrations(raw) {
  const out = {};
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
  for (const [serviceId, fields] of Object.entries(raw)) {
    if (!INTEGRATION_KEY_RE.test(serviceId)) continue;
    if (!fields || typeof fields !== "object" || Array.isArray(fields)) continue;
    const clean = {};
    for (const [fieldKey, value] of Object.entries(fields)) {
      if (!INTEGRATION_KEY_RE.test(fieldKey)) continue;
      if (typeof value !== "string" || value.length > MAX_FIELD_VALUE_CHARS) continue;
      clean[fieldKey] = value;
    }
    if (Object.keys(clean).length > 0) out[serviceId] = clean;
  }
  return out;
}

export function normalisePreferences(p) {
  const src = (p && typeof p === "object") ? p : {};
  const strOrNull = (v) => (typeof v === "string" && v.trim() !== "") ? v : null;
  const numOrNull = (v) => (typeof v === "number" && Number.isFinite(v)) ? v : null;
  return {
    share_location_enabled: src.share_location_enabled === true,
    share_timezone_enabled: src.share_timezone_enabled === true,
    reply_language: strOrNull(src.reply_language),
    additional_instructions: strOrNull(src.additional_instructions),
    temperature: numOrNull(src.temperature),
    memory_enabled: src.memory_enabled === true,
  };
}

export function sanitiseBlueprintEntry(entry) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
  const name = typeof entry.name === "string" ? entry.name.trim() : "";
  if (!SLUG_RE.test(name)) return null;
  const graph = entry.graph;
  if (!graph || typeof graph !== "object" || Array.isArray(graph)) return null;
  if (JSON.stringify(graph).length > MAX_GRAPH_CHARS) return null;
  const description = typeof entry.description === "string"
    ? entry.description.slice(0, MAX_DESCRIPTION_CHARS)
    : "";
  return { name, description, graph };
}

export function sanitiseTaskEntry(entry) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
  const name = typeof entry.name === "string" ? entry.name.trim() : "";
  const blueprint = typeof entry.blueprint === "string" ? entry.blueprint.trim() : "";
  if (!SLUG_RE.test(name) || !SLUG_RE.test(blueprint)) return null;
  return { name, blueprint };
}

/**
 * @param {object} args
 * @param {object} args.preferences - the six user_preferences fields
 * @param {object} [args.integrations] - `{ service_id: { field_key: value } }`
 * @param {Storage} [args.localStorage]
 * @param {any[]} [args.blueprints]
 * @param {any[]} [args.tasks]
 * @param {Date} [now]
 */
export function buildExportPayload(
  { preferences, integrations, localStorage, blueprints, tasks },
  now = new Date(),
) {
  const ls = {};
  if (localStorage) {
    for (const key of ALLOWED_LS_KEYS) {
      let v = null;
      try { v = localStorage.getItem(key); } catch (_e) {}
      if (v != null) ls[key] = v;
    }
  }
  const cleanBlueprints = Array.isArray(blueprints)
    ? blueprints.map(sanitiseBlueprintEntry).filter((b) => b !== null)
    : [];
  const cleanTasks = Array.isArray(tasks)
    ? tasks.map(sanitiseTaskEntry).filter((t) => t !== null)
    : [];
  return {
    app: EXPORT_APP,
    kind: EXPORT_KIND,
    version: EXPORT_VERSION,
    exported_at: now.toISOString(),
    preferences: normalisePreferences(preferences),
    integrations: sanitiseIntegrations(integrations),
    localStorage: ls,
    blueprints: cleanBlueprints,
    tasks: cleanTasks,
  };
}

export function parseImportFile(text) {
  let obj;
  try {
    obj = JSON.parse(text);
  } catch (_e) {
    throw new Error("file is not valid JSON");
  }
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) {
    throw new Error("file is not a JSON object");
  }
  if (obj.kind !== EXPORT_KIND) {
    throw new Error("file is not a nagent settings export (bad kind)");
  }
  if (obj.version !== EXPORT_VERSION) {
    throw new Error(
      `unsupported export version ${JSON.stringify(obj.version)} (expected ${EXPORT_VERSION})`,
    );
  }
  const rawLs = (obj.localStorage && typeof obj.localStorage === "object" && !Array.isArray(obj.localStorage))
    ? obj.localStorage
    : {};
  const ls = {};
  for (const key of ALLOWED_LS_KEYS) {
    if (Object.prototype.hasOwnProperty.call(rawLs, key) && typeof rawLs[key] === "string") {
      ls[key] = rawLs[key];
    }
  }
  const blueprints = Array.isArray(obj.blueprints)
    ? obj.blueprints.map(sanitiseBlueprintEntry).filter((b) => b !== null)
    : [];
  const tasks = Array.isArray(obj.tasks)
    ? obj.tasks.map(sanitiseTaskEntry).filter((t) => t !== null)
    : [];
  return {
    preferences: normalisePreferences(obj.preferences),
    integrations: sanitiseIntegrations(obj.integrations),
    localStorage: ls,
    blueprints,
    tasks,
  };
}

export function importSummary(parsed, fileName) {
  const lsCount = Object.keys(parsed.localStorage).length;
  const integrationCount = Object.keys(parsed.integrations).length;
  const blueprintCount = parsed.blueprints.length;
  const taskCount = parsed.tasks.length;
  const credsNote = integrationCount > 0
    ? ` It also restores ${integrationCount} integration(s) — the file contains their credentials in clear text and they are re-encrypted into this instance's vault.`
    : "";
  return {
    fileName: fileName || "settings file",
    lsCount,
    integrationCount,
    blueprintCount,
    taskCount,
    text: `Import ${lsCount} local setting(s), the 6 preferences, ${integrationCount} integration(s), ${blueprintCount} blueprint(s) and ${taskCount} task(s) from "${fileName || "settings file"}"? Matching settings on this instance are overwritten.${credsNote}`,
  };
}
