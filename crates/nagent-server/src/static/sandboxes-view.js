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
const GH_ACCOUNTS_PATH = "/api/integrations/github/accounts";
const reposPath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/repos`;
const clonePath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/clone`;

let sandboxes = [];          // [{id, name, root, size_bytes, created_at}]
let enabled = false;
let cachedSessionId = null;  // server session id the pill state was loaded for
let selectedId = "";         // currently selected sandbox id ("" = none)
let ghAccounts = null;       // cached [{name, username, is_default}] from the accounts endpoint
const openDetails = new Set(); // sandbox ids whose repos/clone panel is open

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
    const reposBtn = document.createElement("button");
    reposBtn.type = "button";
    reposBtn.className = "ghost";
    reposBtn.textContent = openDetails.has(sb.id) ? "Hide repos" : "Repos";
    reposBtn.title = "Cloned git repos of this sandbox (git/ directory)";
    reposBtn.addEventListener("click", () => {
      if (openDetails.has(sb.id)) {
        openDetails.delete(sb.id);
      } else {
        openDetails.add(sb.id);
        void refreshRepos(sb);
      }
      renderList();
    });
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
    actionsTd.appendChild(reposBtn);
    actionsTd.appendChild(renameBtn);
    actionsTd.appendChild(delBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
    if (openDetails.has(sb.id)) {
      tbody.appendChild(buildDetailRow(sb));
      void refreshRepos(sb);
    }
  }
}

// ---- repos panel: clone form + cloned-repo list (plan 1796827409303) -------

function buildDetailRow(sb) {
  const tr = document.createElement("tr");
  tr.className = "sandbox-detail-row";
  tr.dataset.id = sb.id;
  const td = document.createElement("td");
  td.colSpan = 4;
  td.className = "sandbox-detail-cell";

  const reposTable = document.createElement("table");
  reposTable.className = "prs-table sandbox-repos-table";
  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  for (const h of ["Repo", "Branch", "Remote", "Size", ""]) {
    const th = document.createElement("th");
    th.scope = "col";
    th.textContent = h;
    headRow.appendChild(th);
  }
  thead.appendChild(headRow);
  reposTable.appendChild(thead);
  const reposBody = document.createElement("tbody");
  reposBody.className = "sandbox-repos-list";
  reposTable.appendChild(reposBody);

  const form = document.createElement("form");
  form.className = "sandbox-clone-form";
  const repoInput = document.createElement("input");
  repoInput.type = "text";
  repoInput.required = true;
  repoInput.className = "sandbox-clone-repo";
  repoInput.placeholder = "owner/repo or https://github.com/owner/repo";
  repoInput.autocomplete = "off";
  repoInput.spellcheck = false;
  repoInput.title = "GitHub repo to clone (owner/repo or full https URL)";
  const accountSel = document.createElement("select");
  accountSel.className = "sandbox-clone-account";
  accountSel.title = "GitHub account whose token is used (private repos need an account with access)";
  void fillAccounts(accountSel);
  const branchInput = document.createElement("input");
  branchInput.type = "text";
  branchInput.placeholder = "branch (default)";
  branchInput.autocomplete = "off";
  branchInput.spellcheck = false;
  branchInput.title = "Branch to check out; empty = the repo's default branch";
  const destInput = document.createElement("input");
  destInput.type = "text";
  destInput.placeholder = "local dir (repo name)";
  destInput.autocomplete = "off";
  destInput.spellcheck = false;
  destInput.title = "Directory created under this sandbox's git/ (default: the repo name)";
  const depthInput = document.createElement("input");
  depthInput.type = "number";
  depthInput.min = "0";
  depthInput.value = "1";
  depthInput.className = "sandbox-clone-depth";
  depthInput.title = "Clone depth (--depth); 1 = shallow, 0 = full history";
  const submit = document.createElement("button");
  submit.type = "submit";
  submit.className = "primary";
  submit.textContent = "Clone";
  form.appendChild(repoInput);
  form.appendChild(accountSel);
  form.appendChild(branchInput);
  form.appendChild(destInput);
  form.appendChild(depthInput);
  form.appendChild(submit);
  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    const repo = repoInput.value.trim();
    if (!repo) return;
    const depthRaw = Number(depthInput.value);
    const depth = Number.isFinite(depthRaw) && depthRaw >= 0 ? Math.floor(depthRaw) : 1;
    void cloneRepo(sb, {
      repo,
      account: accountSel.value || undefined,
      branch: branchInput.value.trim() || undefined,
      dest: destInput.value.trim() || undefined,
      depth,
    }, form);
  });

  const status = document.createElement("p");
  status.className = "prs-status sandbox-detail-status";
  status.setAttribute("role", "status");
  status.setAttribute("aria-live", "polite");

  td.appendChild(reposTable);
  td.appendChild(form);
  td.appendChild(status);
  tr.appendChild(td);
  return tr;
}

function detailStatusEl(sb) {
  return document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-detail-status`,
  );
}

function setDetailStatus(sb, message, isError) {
  const el = detailStatusEl(sb);
  if (!el) return;
  el.textContent = message || "";
  el.dataset.state = isError ? "error" : message ? "ok" : "";
}

async function fillAccounts(select) {
  if (ghAccounts === null) {
    try {
      const body = await apiFetch(GH_ACCOUNTS_PATH, "GET");
      ghAccounts = (body && body.accounts) || [];
    } catch (_e) {
      ghAccounts = [];
    }
  }
  select.textContent = "";
  if (!ghAccounts.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.disabled = true;
    opt.textContent = "GitHub not configured";
    select.appendChild(opt);
    return;
  }
  for (const a of ghAccounts) {
    const opt = document.createElement("option");
    opt.value = a.name;
    const label = a.username ? `${a.name} · ${a.username}` : a.name;
    opt.textContent = a.is_default ? `${label} (default)` : label;
    select.appendChild(opt);
  }
}

async function cloneRepo(sb, values, form) {
  const submit = form ? form.querySelector("button[type=\"submit\"]") : null;
  if (submit) submit.disabled = true;
  setDetailStatus(sb, `Cloning ${values.repo} into ${sb.name}/git/…`);
  let message = null;
  let isError = false;
  try {
    const body = await apiFetch(clonePath(sb.id), "POST", values);
    const size = body.size_bytes != null ? ` — ${fmtSize(body.size_bytes)}` : "";
    const dur = body.duration_ms != null ? ` in ${(body.duration_ms / 1000).toFixed(1)} s` : "";
    message = `Cloned ${body.dest} (branch ${body.branch || "?"}) into ${sb.name}/git/${body.dest}${size}${dur}.`;
    await refreshSandboxes();
    await refreshRepos(sb);
  } catch (err) {
    const detail = err.data && (err.data.stderr || err.data.error)
      ? `: ${err.data.stderr || err.data.error}`
      : "";
    message = `Clone failed${detail}`;
    isError = true;
  }
  // Set after the refreshes: refreshSandboxes() re-renders the open
  // detail row, which would wipe a status set beforehand.
  setDetailStatus(sb, message, isError);
  if (submit) submit.disabled = false;
}

async function refreshRepos(sb) {
  const tbody = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-repos-list`,
  );
  if (!tbody) return;
  try {
    const body = await apiFetch(reposPath(sb.id), "GET");
    renderRepos(tbody, sb, (body && body.data) || []);
  } catch (err) {
    tbody.textContent = "";
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 5;
    td.textContent = `Could not load repos: ${err.message}`;
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
}

function renderRepos(tbody, sb, repos) {
  tbody.textContent = "";
  if (!repos.length) {
    const tr = document.createElement("tr");
    tr.className = "sandbox-repos-empty";
    const td = document.createElement("td");
    td.colSpan = 5;
    td.textContent = "No repo cloned yet — use the form below (clones land in this sandbox's git/ directory).";
    tr.appendChild(td);
    tbody.appendChild(tr);
    return;
  }
  for (const r of repos) {
    const tr = document.createElement("tr");
    const destTd = document.createElement("td");
    const code = document.createElement("code");
    code.textContent = r.dest;
    destTd.appendChild(code);
    tr.appendChild(destTd);
    const branchTd = document.createElement("td");
    branchTd.textContent = r.branch || "—";
    tr.appendChild(branchTd);
    const remoteTd = document.createElement("td");
    remoteTd.className = "sandbox-repo-remote";
    remoteTd.textContent = r.remote || "—";
    remoteTd.title = r.remote || "";
    tr.appendChild(remoteTd);
    const sizeTd = document.createElement("td");
    sizeTd.textContent = fmtSize(r.size_bytes);
    tr.appendChild(sizeTd);
    const actionsTd = document.createElement("td");
    actionsTd.className = "sandbox-actions-cell";
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "ghost danger";
    delBtn.textContent = "Delete";
    delBtn.addEventListener("click", () => deleteRepo(sb, r.dest));
    actionsTd.appendChild(delBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
  }
}

async function deleteRepo(sb, dest) {
  const ok = await window.nagentConfirm(
    `Delete the cloned repo “${dest}” (${sb.name}/git/${dest}) and ALL its files on the server? This is permanent.`,
    { confirmLabel: "Delete" },
  );
  if (!ok) return;
  setDetailStatus(sb, `Deleting ${dest} from ${sb.name}…`);
  try {
    await apiFetch(`${reposPath(sb.id)}/${encodeURIComponent(dest)}`, "DELETE");
    await refreshSandboxes();
    await refreshRepos(sb);
    setDetailStatus(sb, `Deleted ${dest} from ${sb.name}.`);
  } catch (err) {
    setDetailStatus(sb, `Could not delete ${dest}: ${err.message}`, true);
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
