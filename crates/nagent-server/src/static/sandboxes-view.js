// nagent — Sandboxes tab + composer pill (plan 1796759253278).
//
// Per-user filesystem dev sandboxes, CRUD-only in v1 (no file
// explorer, no preview). The tab is gated on the `/api/features`
// `sandboxes` flag (server `[sandboxes].enabled`) via
// `__nagentMode.setSandboxesEnabled`, same pattern as the Stories /
// PRs tabs.
//
// The composer pill (`#chat-sandbox-wrap` next to the model picker)
// persists the selection server-side on the chat session
// (`PATCH /v1/chat/session/:sid {sandbox}`) and `chat/stream.js`
// sends it as `body.sandbox` (id only, never a path) on every turn.
// If the selected sandbox is deleted, the pill falls back to
// "No sandbox".

import { getServerSessionId } from "/static/chat/server-session.js";
import { subscribeFeatures, feature } from "/static/chat/features.js";

const LIST_PATH = "/api/sandboxes";

let sandboxes = [];          // [{id, name, root, size_bytes, created_at}]
let enabled = false;
let cachedSessionId = null;  // server session id the pill state was loaded for
let selectedId = "";         // currently selected sandbox id ("" = none)

const $ = (id) => document.getElementById(id);

function setStatus(message, isError) {
  const el = $("sandbox-status");
  if (!el) return;
  el.textContent = message || "";
  el.dataset.state = isError ? "error" : message ? "ok" : "";
}

async function apiFetch(path, method, body) {
  const resp = await fetch(path, {
    method,
    credentials: "same-origin",
    cache: "no-store",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
      ...window.nagentAuth?.csrfHeaders(),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await resp.text();
  let parsed = null;
  try { parsed = text ? JSON.parse(text) : null; } catch (_e) { parsed = null; }
  if (!resp.ok) {
    const err = new Error((parsed && (parsed.error || parsed.message)) || `HTTP ${resp.status}`);
    err.status = resp.status;
    err.data = parsed;
    throw err;
  }
  return parsed;
}

function fmtSize(bytes) {
  const n = Number(bytes) || 0;
  if (n >= 1 << 30) return (n / (1 << 30)).toFixed(1) + " GiB";
  if (n >= 1 << 20) return (n / (1 << 20)).toFixed(1) + " MiB";
  if (n >= 1 << 10) return (n / (1 << 10)).toFixed(1) + " KiB";
  return n + " B";
}

function fmtDate(iso) {
  const d = iso ? new Date(iso) : null;
  return d && !Number.isNaN(d.getTime()) ? d.toLocaleString() : (iso || "");
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => (
    { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]
  ));
}

// ---- list rendering --------------------------------------------------------

function renderList() {
  const tbody = $("sandbox-list");
  if (!tbody) return;
  tbody.textContent = "";
  if (!sandboxes.length) {
    const tr = document.createElement("tr");
    tr.className = "sandbox-empty";
    const td = document.createElement("td");
    td.colSpan = 4;
    td.textContent = "No sandbox yet — create one above. Its directory lives under the server's configured base_dir and is attached to a chat session or a task.";
    tr.appendChild(td);
    tbody.appendChild(tr);
    return;
  }
  for (const sb of sandboxes) {
    const tr = document.createElement("tr");
    tr.dataset.id = sb.id;

    const nameTd = document.createElement("td");
    nameTd.className = "sandbox-name-cell";
    nameTd.innerHTML = `<code>${escapeHtml(sb.name)}</code>`;
    tr.appendChild(nameTd);

    const sizeTd = document.createElement("td");
    sizeTd.className = "sandbox-size-cell";
    sizeTd.textContent = fmtSize(sb.size_bytes);
    tr.appendChild(sizeTd);

    const dateTd = document.createElement("td");
    dateTd.className = "sandbox-date-cell";
    dateTd.textContent = fmtDate(sb.created_at);
    tr.appendChild(dateTd);

    const actionsTd = document.createElement("td");
    actionsTd.className = "sandbox-actions-cell";
    const renameBtn = document.createElement("button");
    renameBtn.type = "button";
    renameBtn.className = "ghost";
    renameBtn.textContent = "Rename";
    renameBtn.addEventListener("click", () => startRename(tr, sb));
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "ghost danger";
    delBtn.textContent = "Delete";
    delBtn.addEventListener("click", () => deleteSandbox(sb));
    actionsTd.appendChild(renameBtn);
    actionsTd.appendChild(delBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
  }
}

function startRename(tr, sb) {
  const nameTd = tr.querySelector(".sandbox-name-cell");
  if (!nameTd || nameTd.querySelector("input")) return;
  nameTd.textContent = "";
  const input = document.createElement("input");
  input.type = "text";
  input.value = sb.name;
  input.maxLength = 64;
  input.autocomplete = "off";
  input.spellcheck = false;
  input.className = "sandbox-rename-input";
  const save = document.createElement("button");
  save.type = "button";
  save.className = "ghost";
  save.textContent = "Save";
  const cancel = document.createElement("button");
  cancel.type = "button";
  cancel.className = "ghost";
  cancel.textContent = "Cancel";
  nameTd.appendChild(input);
  nameTd.appendChild(save);
  nameTd.appendChild(cancel);
  input.focus();
  input.select();
  const commit = async () => {
    const name = input.value.trim();
    if (!name || name === sb.name) { renderList(); return; }
    try {
      await apiFetch(`${LIST_PATH}/${encodeURIComponent(sb.id)}`, "PATCH", { name });
      await refreshSandboxes();
      setStatus(`Renamed to ${name}.`);
    } catch (err) {
      setStatus(`Could not rename: ${err.message}`, true);
      renderList();
    }
  };
  save.addEventListener("click", commit);
  cancel.addEventListener("click", () => renderList());
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); commit(); }
    if (ev.key === "Escape") renderList();
  });
}

async function deleteSandbox(sb) {
  const ok = await window.nagentConfirm(
    `Delete the sandbox “${sb.name}” and ALL its files on the server? This is permanent.`,
    { confirmLabel: "Delete" },
  );
  if (!ok) return;
  try {
    await apiFetch(`${LIST_PATH}/${encodeURIComponent(sb.id)}`, "DELETE");
    await refreshSandboxes();
    setStatus(`Deleted ${sb.name}.`);
  } catch (err) {
    setStatus(`Could not delete: ${err.message}`, true);
  }
}

// ---- CRUD actions ----------------------------------------------------------

async function refreshSandboxes() {
  const body = await apiFetch(LIST_PATH, "GET");
  sandboxes = (body && body.data) || [];
  renderList();
  renderPillOptions();
  // A deleted selection falls back to "No sandbox" (and is persisted
  // on the session best-effort).
  if (selectedId && !sandboxes.some((s) => s.id === selectedId)) {
    selectedId = "";
    renderPill();
    void persistSessionSandbox(null).catch(() => {});
  }
}

async function createSandbox(name) {
  await apiFetch(LIST_PATH, "POST", { name });
  await refreshSandboxes();
}

// ---- composer pill ---------------------------------------------------------

function renderPillOptions() {
  const sel = $("chat-sandbox");
  if (!sel) return;
  const current = sel.value;
  sel.textContent = "";
  const none = document.createElement("option");
  none.value = "";
  none.textContent = "No sandbox";
  sel.appendChild(none);
  for (const sb of sandboxes) {
    const opt = document.createElement("option");
    opt.value = sb.id;
    opt.textContent = sb.name;
    sel.appendChild(opt);
  }
  sel.value = sandboxes.some((s) => s.id === current) ? current : "";
}

function renderPill() {
  const sel = $("chat-sandbox");
  const wrap = $("chat-sandbox-wrap");
  if (wrap) wrap.hidden = !enabled;
  if (sel) sel.value = selectedId || "";
}

async function loadSessionSandbox() {
  const sid = await getServerSessionId();
  if (!sid) { selectedId = ""; renderPill(); return; }
  if (cachedSessionId === sid) return;
  cachedSessionId = sid;
  try {
    const info = await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "GET");
    selectedId = (info && info.sandbox_id) || "";
  } catch (_e) {
    selectedId = "";
  }
  renderPill();
}

async function persistSessionSandbox(idOrNull) {
  const sid = await getServerSessionId();
  if (!sid) return;
  await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "PATCH", {
    sandbox: idOrNull || null,
  });
  cachedSessionId = sid;
}

/// Sandbox id to send as `body.sandbox` on the next chat turn
/// (`null` = none). Refreshes the cached session selection when the
/// active server session changed.
export async function currentSandboxIdForSend() {
  if (!enabled) return null;
  const sid = await getServerSessionId();
  if (!sid) return null;
  if (cachedSessionId !== sid) await loadSessionSandbox();
  return selectedId || null;
}

// ---- wiring ----------------------------------------------------------------

// The composer pill lives inside `#chat-form`, which is a Vue mount
// (chat-composer-view.js): the mount replaces the form's children, so
// `#chat-sandbox` only exists in its final form after
// `nagent:composer-mounted`. Wire on that event (plus a direct call
// for the already-mounted case); the `__nagentWired` expando is
// per-element, so the pre-mount node and the post-mount node are each
// wired exactly once.
function wirePill() {
  const sel = $("chat-sandbox");
  if (!sel || sel.__nagentWired) return;
  sel.__nagentWired = true;
  sel.addEventListener("change", async () => {
    selectedId = sel.value || "";
    renderPill();
    try {
      await persistSessionSandbox(selectedId || null);
    } catch (err) {
      setStatus(`Could not attach the sandbox to this session: ${err.message}`, true);
    }
  });
  renderPillOptions();
  renderPill();
}

// `#sandbox-create-form` lives inside `#app-shell-template`, which
// auth.js clones into `#app-root` only on `app-shell-mounted` — at
// module load time the form is not in the document yet, so the
// submit wiring must re-run when the shell lands. The
// `__nagentWired` expando is per-element: the pre-mount node and
// each post-clone node are wired exactly once (same pattern as the
// composer pill above).
function wireCreateForm() {
  const form = $("sandbox-create-form");
  if (!form || form.__nagentWired) return;
  form.__nagentWired = true;
  const nameInput = $("sandbox-create-name");
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const name = (nameInput?.value || "").trim();
    if (!name) return;
    setStatus("Creating…");
    try {
      await createSandbox(name);
      if (nameInput) nameInput.value = "";
      setStatus(`Created ${name}.`);
    } catch (err) {
      setStatus(`Could not create: ${err.message}`, true);
    }
  });
}

function wire() {
  window.addEventListener("nagent:composer-mounted", wirePill);
  wirePill();
  wireCreateForm();
  window.addEventListener("app-shell-mounted", wireCreateForm);

  document.addEventListener("modechange", (e) => {
    if (e.detail && e.detail.mode === "sandboxes" && enabled) {
      refreshSandboxes().catch((err) => setStatus(`Could not load sandboxes: ${err.message}`, true));
    }
    if (e.detail && e.detail.mode === "discussion") void loadSessionSandbox();
  });
}

function applyFeatures(features) {
  enabled = Boolean(features && features.sandboxes);
  window.__nagentMode?.setSandboxesEnabled?.(enabled);
  renderPill();
  if (enabled) {
    refreshSandboxes().catch((err) => setStatus(`Could not load sandboxes: ${err.message}`, true));
    void loadSessionSandbox();
  }
}

function init() {
  enabled = feature("sandboxes");
  window.__nagentMode?.setSandboxesEnabled?.(enabled);
  wire();
  renderPill();
  subscribeFeatures(applyFeatures);
  if (enabled) {
    refreshSandboxes().catch(() => {});
    void loadSessionSandbox();
  }
}

init();
