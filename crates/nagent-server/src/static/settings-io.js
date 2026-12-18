import {
  buildExportPayload,
  importSummary,
  parseImportFile,
} from "/static/settings-io-core.js";
import { currentFlags, saveToServer } from "/static/preferences.js";
import { downloadBlob } from "/static/chat-export.js";
import { wireOnce } from "/static/wired.js";
import { settingsIoView } from "/static/settings-io-view.js";
import { exportDialog } from "/static/settings-export-view.js";
import { llmDefaultsApi } from "/static/settings-llm.js";
import { chat } from "/static/chat.js";

function csrf() {
  return window.nagentAuth?.csrfHeaders?.() || {};
}

function setStatus(_el, text) {
  settingsIoView.setStatus(text);
}

async function collectServerList(path) {
  try {
    const resp = await fetch(path, {
      credentials: "same-origin",
      cache: "no-store",
    });
    if (!resp.ok) return [];
    const body = await resp.json();
    return Array.isArray(body?.data) ? body.data : [];
  } catch (_e) {
    return [];
  }
}

async function collectBlueprintsAndTasks() {
  const [blueprints, tasks] = await Promise.all([
    collectServerList("/api/blueprints"),
    collectServerList("/api/tasks"),
  ]);
  return { blueprints, tasks };
}

async function fetchServerExport(password) {
  const resp = await fetch("/api/me/settings/export", {
    method: "POST",
    credentials: "same-origin",
    cache: "no-store",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({ password }),
  });
  if (resp.status === 404) return null; 
  if (resp.status === 401 || resp.status === 403) {
    const err = new Error("incorrect password");
    err.code = "bad_password";
    throw err;
  }
  if (resp.status === 429) {
    const err = new Error("too many attempts, try again later");
    err.code = "rate_limited";
    throw err;
  }
  if (!resp.ok) {
    const err = new Error(`export failed (HTTP ${resp.status})`);
    err.code = "http";
    throw err;
  }
  return resp.json();
}

function downloadPayload(payload, statusEl) {
  const d = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}`;
  downloadBlob(
    JSON.stringify(payload, null, 2),
    "application/json",
    `nagent-settings-${stamp}.json`,
  );
  const integrationCount = Object.keys(payload.integrations || {}).length;
  const autonomyCount = (payload.schedules?.length || 0)
    + (payload.webhook_bindings?.length || 0)
    + (payload.monitors?.length || 0);
  const autonomyNote = autonomyCount > 0
    ? `, ${payload.schedules?.length || 0} schedule(s), ${payload.webhook_bindings?.length || 0} webhook binding(s), ${payload.monitors?.length || 0} monitor(s)`
    : "";
  setStatus(
    statusEl,
    `Exported ${Object.keys(payload.localStorage).length} local key(s), preferences, `
      + `${integrationCount} integration(s), ${payload.blueprints.length} blueprint(s), ${payload.tasks.length} task(s)${autonomyNote}. `
      + `The file contains your integration credentials in clear text — keep it safe.`,
  );
}

async function handleExportLocalOnly(statusEl) {
  setStatus(statusEl, "Exporting…");
  const flags = currentFlags();
  const { blueprints, tasks } = await collectBlueprintsAndTasks();
  const payload = buildExportPayload({
    preferences: {
      share_location_enabled: !!flags.location,
      share_timezone_enabled: !!flags.timezone,
      reply_language: flags.reply_language,
      additional_instructions: flags.additional_instructions,
      temperature: flags.temperature,
      memory_enabled: !!flags.memory_enabled,
      subtask_model: flags.subtask_model,
      sandbox_write: flags.sandbox_write,
      sandbox_exec: flags.sandbox_exec,
    },
    integrations: {},
    localStorage: globalThis.localStorage,
    blueprints,
    tasks,
  });
  downloadPayload(payload, statusEl);
}

function handleExport(statusEl) {
  if (!window.nagentAuth) {
    return handleExportLocalOnly(statusEl);
  }
  exportDialog.open();
}

function applyPreferencesToDom(p) {
  const sysValue = p.additional_instructions || "";
  const tempValue = p.temperature != null ? String(p.temperature) : "0.8";
  llmDefaultsApi.set(sysValue, tempValue, p.subtask_model || "");
  const lang = document.getElementById("chat-reply-language");
  if (lang) {
    const v = p.reply_language || "";
    if (Array.from(lang.options).some((o) => o.value === v)) lang.value = v;
  }
  const loc = document.getElementById("chat-location-toggle");
  if (loc) loc.checked = p.share_location_enabled;
  const tz = document.getElementById("chat-timezone-toggle");
  if (tz) tz.checked = p.share_timezone_enabled;
  const mem = document.getElementById("chat-memory-toggle");
  if (mem) mem.checked = p.memory_enabled;
}

async function importOneBlueprint(bp) {
  const body = JSON.stringify({
    name: bp.name,
    description: bp.description || "",
    graph: bp.graph,
  });
  let resp = await fetch("/api/blueprints", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body,
  });
  if (resp.status === 409) {
    resp = await fetch(`/api/blueprints/${encodeURIComponent(bp.name)}`, {
      method: "PUT",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", ...csrf() },
      body,
    });
  }
  return resp.ok;
}

async function importOneTask(t) {
  const body = JSON.stringify({
    name: t.name,
    blueprint: t.blueprint,
    params: t.params || {},
    require_green_ci: t.require_green_ci === true,
  });
  let resp = await fetch("/api/tasks", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body,
  });
  if (resp.status === 409) {
    resp = await fetch(`/api/tasks/${encodeURIComponent(t.name)}`, {
      method: "PUT",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", ...csrf() },
      body,
    });
  }
  return resp.ok;
}

async function importOneIntegration(serviceId, fields) {
  const resp = await fetch(`/api/integrations/${encodeURIComponent(serviceId)}/credentials`, {
    method: "PUT",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({ fields }),
  });
  return resp.ok || resp.status === 204;
}

async function importOneSchedule(s) {
  const resp = await fetch(`/api/tasks/${encodeURIComponent(s.task)}/schedule`, {
    method: "PUT",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({
      cron: s.cron,
      enabled: s.enabled,
      autonomy: s.autonomy,
      report: s.report,
    }),
  });
  return resp.ok;
}

async function importOneWebhookBinding(b) {
  const resp = await fetch("/api/webhook-bindings", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({
      repo: b.repo,
      event: b.event,
      task: b.task,
      enabled: b.enabled,
    }),
  });
  return resp.ok;
}

async function importOneMonitor(m) {
  const resp = await fetch("/api/monitors", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({
      name: m.name,
      kind: m.kind,
      repo: m.repo,
      interval_secs: m.interval_secs,
      task: m.task,
      enabled: m.enabled,
    }),
  });
  return resp.ok;
}

async function handleImportFile(fileInput, statusEl) {
  const file = fileInput.files && fileInput.files[0];
  fileInput.value = "";
  if (!file) return;
  let text;
  try {
    text = await file.text();
  } catch (_e) {
    setStatus(statusEl, "Could not read the selected file.");
    return;
  }
  let parsed;
  try {
    parsed = parseImportFile(text);
  } catch (e) {
    setStatus(statusEl, `Import refused: ${e.message}`);
    return;
  }
  const summary = importSummary(parsed, file.name);
  if (!(await window.nagentConfirm(summary.text))) {
    setStatus(statusEl, "Import cancelled.");
    return;
  }
  for (const [k, v] of Object.entries(parsed.localStorage)) {
    try { globalThis.localStorage.setItem(k, v); } catch (_e) {}
  }
  const p = parsed.preferences;
  saveToServer(
    p.share_location_enabled,
    p.share_timezone_enabled,
    p.reply_language,
    p.additional_instructions,
    p.temperature,
    p.memory_enabled,
    p.subtask_model ?? null,
    p.sandbox_write ?? null,
    p.sandbox_exec ?? null,
  );
  let blueprintOk = 0;
  let blueprintFail = 0;
  for (const bp of parsed.blueprints) {
    try {
      if (await importOneBlueprint(bp)) blueprintOk += 1;
      else blueprintFail += 1;
    } catch (_e) {
      blueprintFail += 1;
    }
  }
  let taskOk = 0;
  let taskFail = 0;
  for (const t of parsed.tasks) {
    try {
      if (await importOneTask(t)) taskOk += 1;
      else taskFail += 1;
    } catch (_e) {
      taskFail += 1;
    }
  }
  let integrationOk = 0;
  let integrationFail = 0;
  for (const [serviceId, fields] of Object.entries(parsed.integrations)) {
    try {
      if (await importOneIntegration(serviceId, fields)) integrationOk += 1;
      else integrationFail += 1;
    } catch (_e) {
      integrationFail += 1;
    }
  }
  let scheduleOk = 0;
  let scheduleFail = 0;
  for (const s of parsed.schedules) {
    try {
      if (await importOneSchedule(s)) scheduleOk += 1;
      else scheduleFail += 1;
    } catch (_e) {
      scheduleFail += 1;
    }
  }
  let bindingOk = 0;
  let bindingFail = 0;
  for (const b of parsed.webhook_bindings) {
    try {
      if (await importOneWebhookBinding(b)) bindingOk += 1;
      else bindingFail += 1;
    } catch (_e) {
      bindingFail += 1;
    }
  }
  let monitorOk = 0;
  let monitorFail = 0;
  for (const m of parsed.monitors) {
    try {
      if (await importOneMonitor(m)) monitorOk += 1;
      else monitorFail += 1;
    } catch (_e) {
      monitorFail += 1;
    }
  }
  applyPreferencesToDom(p);
  chat.refreshSettingsUi();
  const failNote = [
    integrationFail ? `${integrationFail} integration(s) refused` : "",
    blueprintFail ? `${blueprintFail} blueprint(s) refused` : "",
    taskFail ? `${taskFail} task(s) refused` : "",
    scheduleFail ? `${scheduleFail} schedule(s) refused` : "",
    bindingFail ? `${bindingFail} webhook binding(s) refused` : "",
    monitorFail ? `${monitorFail} monitor(s) refused` : "",
  ].filter(Boolean).join(", ");
  const autonomyNote = (scheduleOk > 0 || bindingOk > 0 || monitorOk > 0)
    ? `, ${scheduleOk} schedule(s), ${bindingOk} webhook binding(s), ${monitorOk} monitor(s)`
    : "";
  setStatus(
    statusEl,
    `Imported ${summary.lsCount} local key(s), preferences, ${integrationOk} integration(s), ${blueprintOk} blueprint(s), ${taskOk} task(s)${autonomyNote}${failNote ? ` (${failNote})` : ""}.`,
  );
}

function wireSettingsIo() {
  const fileInput = document.getElementById("settings-import-file");
  if (!fileInput) return;
  wireOnce(fileInput, () => {
    fileInput.addEventListener("change", () => {
      handleImportFile(fileInput, document.getElementById("settings-io-status")).catch((e) => {
        console.warn("settings import failed", e);
        setStatus(document.getElementById("settings-io-status"), "Import failed.");
      });
    });
  });
}

{
  const statusEl = () => document.getElementById("settings-io-status");
  document.addEventListener("nagent:settings-io-export", () => {
    Promise.resolve(handleExport(statusEl())).catch((e) => {
      console.warn("settings export failed", e);
      setStatus(statusEl(), "Export failed.");
    });
  });
  document.addEventListener("nagent:settings-io-import", () => {
    document.getElementById("settings-import-file")?.click();
  });
  document.addEventListener("nagent:settings-export-submit", async (e) => {
    const password = e.detail?.password ?? "";
    if (!password) return;
    const dlg = exportDialog;
    setStatus(statusEl(), "Exporting…");
    try {
      const server = await fetchServerExport(password);
      if (server === null) {
        dlg?.done();
        await handleExportLocalOnly(statusEl());
        return;
      }
      const payload = buildExportPayload({
        preferences: server.preferences,
        integrations: server.integrations,
        localStorage: globalThis.localStorage,
        blueprints: server.blueprints,
        tasks: server.tasks,
        schedules: server.schedules,
        webhook_bindings: server.webhook_bindings,
        monitors: server.monitors,
      });
      dlg?.done();
      downloadPayload(payload, statusEl());
    } catch (err) {
      if (err && err.code === "bad_password") {
        dlg?.showError("Incorrect password — export not created.");
        setStatus(statusEl(), "Export cancelled: wrong password.");
      } else if (err && err.code === "rate_limited") {
        dlg?.showError("Too many attempts — wait a moment and retry.");
      } else {
        dlg?.done();
        console.warn("settings export failed", err);
        setStatus(statusEl(), "Export failed.");
      }
    }
  });
  document.addEventListener("nagent:settings-export-cancelled", () => {
    setStatus(statusEl(), "Export cancelled.");
  });
}

window.addEventListener("app-shell-mounted", wireSettingsIo);
wireSettingsIo();
