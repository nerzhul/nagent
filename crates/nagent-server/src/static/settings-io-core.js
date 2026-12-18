export const EXPORT_KIND = "nagent-settings-export";

export const EXPORT_VERSION = 4;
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
  const boolOrNull = (v) => (typeof v === "boolean") ? v : null;
  return {
    share_location_enabled: src.share_location_enabled === true,
    share_timezone_enabled: src.share_timezone_enabled === true,
    reply_language: strOrNull(src.reply_language),
    additional_instructions: strOrNull(src.additional_instructions),
    temperature: numOrNull(src.temperature),
    memory_enabled: src.memory_enabled === true,
    sandbox_write: boolOrNull(src.sandbox_write),
    sandbox_exec: boolOrNull(src.sandbox_exec),
    subtask_model: strOrNull(src.subtask_model),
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
  const params = (entry.params && typeof entry.params === "object" && !Array.isArray(entry.params))
    ? entry.params
    : {};
  const require_green_ci = entry.require_green_ci === true;
  return { name, blueprint, params, require_green_ci };
}

export function sanitiseScheduleEntry(entry) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
  const task = typeof entry.task === "string" ? entry.task.trim() : "";
  const cron = typeof entry.cron === "string" ? entry.cron.trim() : "";
  if (!SLUG_RE.test(task) || cron === "") return null;
  const autonomy = typeof entry.autonomy === "string" ? entry.autonomy.trim() : "l2";
  const report = typeof entry.report === "string" ? entry.report.trim() : "chat_session";
  return {
    task,
    cron,
    enabled: entry.enabled !== false,
    autonomy,
    report,
  };
}

export function sanitiseWebhookBindingEntry(entry) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
  const repo = typeof entry.repo === "string" ? entry.repo.trim() : "";
  const event = typeof entry.event === "string" ? entry.event.trim() : "";
  const task = typeof entry.task === "string" ? entry.task.trim() : "";
  if (repo === "" || event === "" || !SLUG_RE.test(task)) return null;
  return { repo, event, task, enabled: entry.enabled !== false };
}

export function sanitiseMonitorEntry(entry) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) return null;
  const name = typeof entry.name === "string" ? entry.name.trim() : "";
  const kind = typeof entry.kind === "string" ? entry.kind.trim() : "";
  const repo = typeof entry.repo === "string" ? entry.repo.trim() : "";
  const task = typeof entry.task === "string" ? entry.task.trim() : "";
  const interval_secs = (typeof entry.interval_secs === "number" && Number.isFinite(entry.interval_secs))
    ? entry.interval_secs
    : 0;
  if (!SLUG_RE.test(name) || kind === "" || repo === "" || !SLUG_RE.test(task)) return null;
  return { name, kind, repo, interval_secs, task, enabled: entry.enabled !== false };
}

export function buildExportPayload(
  { preferences, integrations, localStorage, blueprints, tasks, schedules, webhook_bindings, monitors },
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
  const cleanSchedules = Array.isArray(schedules)
    ? schedules.map(sanitiseScheduleEntry).filter((s) => s !== null)
    : [];
  const cleanWebhookBindings = Array.isArray(webhook_bindings)
    ? webhook_bindings.map(sanitiseWebhookBindingEntry).filter((b) => b !== null)
    : [];
  const cleanMonitors = Array.isArray(monitors)
    ? monitors.map(sanitiseMonitorEntry).filter((m) => m !== null)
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
    schedules: cleanSchedules,
    webhook_bindings: cleanWebhookBindings,
    monitors: cleanMonitors,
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
  const schedules = Array.isArray(obj.schedules)
    ? obj.schedules.map(sanitiseScheduleEntry).filter((s) => s !== null)
    : [];
  const webhook_bindings = Array.isArray(obj.webhook_bindings)
    ? obj.webhook_bindings.map(sanitiseWebhookBindingEntry).filter((b) => b !== null)
    : [];
  const monitors = Array.isArray(obj.monitors)
    ? obj.monitors.map(sanitiseMonitorEntry).filter((m) => m !== null)
    : [];
  return {
    preferences: normalisePreferences(obj.preferences),
    integrations: sanitiseIntegrations(obj.integrations),
    localStorage: ls,
    blueprints,
    tasks,
    schedules,
    webhook_bindings,
    monitors,
  };
}

export function importSummary(parsed, fileName) {
  const lsCount = Object.keys(parsed.localStorage).length;
  const integrationCount = Object.keys(parsed.integrations).length;
  const blueprintCount = parsed.blueprints.length;
  const taskCount = parsed.tasks.length;
  const scheduleCount = parsed.schedules.length;
  const webhookBindingCount = parsed.webhook_bindings.length;
  const monitorCount = parsed.monitors.length;
  const credsNote = integrationCount > 0
    ? ` It also restores ${integrationCount} integration(s) — the file contains their credentials in clear text and they are re-encrypted into this instance's vault.`
    : "";
  const autonomyNote = (scheduleCount > 0 || webhookBindingCount > 0 || monitorCount > 0)
    ? ` Plus ${scheduleCount} schedule(s), ${webhookBindingCount} webhook binding(s) and ${monitorCount} monitor(s).`
    : "";
  return {
    fileName: fileName || "settings file",
    lsCount,
    integrationCount,
    blueprintCount,
    taskCount,
    scheduleCount,
    webhookBindingCount,
    monitorCount,
    text: `Import ${lsCount} local setting(s), preferences, ${integrationCount} integration(s), ${blueprintCount} blueprint(s), ${taskCount} task(s)${autonomyNote} from "${fileName || "settings file"}"? Matching settings on this instance are overwritten.${credsNote}`,
  };
}
