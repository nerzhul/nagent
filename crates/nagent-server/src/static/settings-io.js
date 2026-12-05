import {
  buildExportPayload,
  importSummary,
  parseImportFile,
} from "/static/settings-io-core.js";
import { currentFlags, saveToServer } from "/static/preferences.js";
import { downloadBlob } from "/static/chat-export.js";

let _wired = false;

function csrf() {
  return window.nagentAuth?.csrfHeaders?.() || {};
}

// The status line is rendered by the Vue mount (settings-io-view.js);
// the `el` argument is kept for call-site compatibility but unused.
function setStatus(_el, text) {
  window.__nagentSettingsIo?.setStatus(text);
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

// Fetch the server-side part of the export (preferences incl. the
// privacy toggles, integrations with decrypted vault fields, blueprints
// and tasks). The export is password-gated server-side
// (POST /api/me/settings/export) because the integrations section
// contains credentials in clear text — required to migrate to
// another instance. Returns null when auth is disabled (the route
// is not mounted); the caller falls back to a local-only export.
async function fetchServerExport(password) {
  const resp = await fetch("/api/me/settings/export", {
    method: "POST",
    credentials: "same-origin",
    cache: "no-store",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({ password }),
  });
  if (resp.status === 404) return null; // auth disabled build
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
  setStatus(
    statusEl,
    `Exported ${Object.keys(payload.localStorage).length} local key(s), preferences, `
      + `${integrationCount} integration(s), ${payload.blueprints.length} blueprint(s) and ${payload.tasks.length} task(s). `
      + `The file contains your integration credentials in clear text — keep it safe.`,
  );
}

// Local-only export for auth-disabled builds (no vault exists there,
// so there are no integration secrets to gate).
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
    },
    integrations: {},
    localStorage: globalThis.localStorage,
    blueprints,
    tasks,
  });
  downloadPayload(payload, statusEl);
}

// Password-gated export: the dialog is a Vue island
// (settings-export-view.js) that dispatches `nagent:settings-export-submit`
// with the typed password; the fetch flow lives in the document-level
// listener below. Fall back to the imperative dialog when the island
// is absent.
function handleExport(statusEl) {
  if (!window.nagentAuth) {
    return handleExportLocalOnly(statusEl);
  }
  if (window.__nagentExportDialog) {
    window.__nagentExportDialog.open();
    return;
  }
  const dialog = document.getElementById("settings-export-dialog");
  const form = document.getElementById("settings-export-form");
  const passwordInput = document.getElementById("settings-export-password");
  const errorEl = document.getElementById("settings-export-error");
  if (!dialog || !form || !passwordInput) {
    return handleExportLocalOnly(statusEl);
  }
  if (errorEl) {
    errorEl.hidden = true;
    errorEl.textContent = "";
  }
  passwordInput.value = "";
  dialog.showModal();
  passwordInput.focus();

  const onSubmit = async (e) => {
    e.preventDefault();
    const password = passwordInput.value;
    if (!password) return;
    setStatus(statusEl, "Exporting…");
    try {
      const server = await fetchServerExport(password);
      if (server === null) {
        dialog.close();
        await handleExportLocalOnly(statusEl);
        return;
      }
      const payload = buildExportPayload({
        preferences: server.preferences,
        integrations: server.integrations,
        localStorage: globalThis.localStorage,
        blueprints: server.blueprints,
        tasks: server.tasks,
      });
      dialog.close();
      downloadPayload(payload, statusEl);
    } catch (err) {
      if (err && err.code === "bad_password") {
        if (errorEl) {
          errorEl.textContent = "Incorrect password — export not created.";
          errorEl.hidden = false;
        }
        passwordInput.value = "";
        passwordInput.focus();
        setStatus(statusEl, "Export cancelled: wrong password.");
      } else if (err && err.code === "rate_limited") {
        if (errorEl) {
          errorEl.textContent = "Too many attempts — wait a moment and retry.";
          errorEl.hidden = false;
        }
      } else {
        dialog.close();
        console.warn("settings export failed", err);
        setStatus(statusEl, "Export failed.");
      }
    }
  };
  form.addEventListener("submit", onSubmit, { once: true });
  const onCancel = () => {
    form.removeEventListener("submit", onSubmit);
    setStatus(statusEl, "Export cancelled.");
  };
  dialog.addEventListener("cancel", onCancel, { once: true });
  dialog.addEventListener("close", () => {
    form.removeEventListener("submit", onSubmit);
    dialog.removeEventListener("cancel", onCancel);
  }, { once: true });
}

function applyPreferencesToDom(p) {
  const sysValue = p.additional_instructions || "";
  const tempValue = p.temperature != null ? String(p.temperature) : "0.8";
  if (window.__nagentLlmDefaults) {
    window.__nagentLlmDefaults.set(sysValue, tempValue);
  } else {
    const sys = document.getElementById("chat-system");
    if (sys) sys.value = sysValue;
    const temp = document.getElementById("chat-temperature");
    if (temp) temp.value = tempValue;
  }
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
  const body = JSON.stringify({ name: t.name, blueprint: t.blueprint, params: t.params || {} });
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

// Restore one integration's fields into this instance's vault
// (PUT re-encrypts with this instance's credentials key). Unknown
// services / unknown fields answer 400 and are counted as refused.
async function importOneIntegration(serviceId, fields) {
  const resp = await fetch(`/api/integrations/${encodeURIComponent(serviceId)}/credentials`, {
    method: "PUT",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json", ...csrf() },
    body: JSON.stringify({ fields }),
  });
  return resp.ok || resp.status === 204;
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
  applyPreferencesToDom(p);
  window.__nagentChat?.refreshSettingsUi?.();
  const failNote = [
    integrationFail ? `${integrationFail} integration(s) refused` : "",
    blueprintFail ? `${blueprintFail} blueprint(s) refused` : "",
    taskFail ? `${taskFail} task(s) refused` : "",
  ].filter(Boolean).join(", ");
  setStatus(
    statusEl,
    `Imported ${summary.lsCount} local key(s), preferences, ${integrationOk} integration(s), ${blueprintOk} blueprint(s), ${taskOk} task(s)${failNote ? ` (${failNote})` : ""}.`,
  );
}

function wireSettingsIoOnce() {
  if (_wired) return;
  const exportBtn = document.getElementById("settings-export-btn");
  if (!exportBtn) return;
  _wired = true;
  const fileInput = document.getElementById("settings-import-file");
  const statusEl = document.getElementById("settings-io-status");
  fileInput?.addEventListener("change", () => {
    handleImportFile(fileInput, statusEl).catch((e) => {
      console.warn("settings import failed", e);
      setStatus(statusEl, "Import failed.");
    });
  });
}

// The export / import buttons are rendered by the Vue mount
// (`settings-io-view.js`) and dispatch these document-level events;
// guarded by window expandos because `document` survives shell
// re-clones and must not be bound twice.
if (!window.__nagentSettingsIoEventsWired) {
  window.__nagentSettingsIoEventsWired = true;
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
    const dlg = window.__nagentExportDialog;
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

window.addEventListener("app-shell-mounted", wireSettingsIoOnce);
wireSettingsIoOnce();
