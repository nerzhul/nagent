import { getServerSessionId } from "/static/chat/server-sync.js";
import { subscribeFeatures, feature } from "/static/chat/features.js";

const LIST_PATH = "/api/sandboxes";
const GH_ACCOUNTS_PATH = "/api/integrations/github/accounts";
const reposPath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/repos`;
const clonePath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/clone`;
const worktreesPath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/worktrees`;
const chatWorktreesPath = (id) => `${LIST_PATH}/${encodeURIComponent(id)}/chat-worktrees`;

let sandboxes = [];          
let enabled = false;
let cachedSessionId = null;  
let selectedId = "";         
let ghAccounts = null;       
const openDetails = new Set(); 
const pullState = new Map();  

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
        void refreshWorktrees(sb);
        void refreshChatWorktrees(sb);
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
      void refreshWorktrees(sb);
      void refreshChatWorktrees(sb);
    }
  }
}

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
  for (const h of ["Repo", "Branch", "Head", "Remote", "Size", ""]) {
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

  const diffHost = document.createElement("div");
  diffHost.className = "sandbox-diff-host";
  diffHost.hidden = true;

  const wtHeader = document.createElement("div");
  wtHeader.className = "sandbox-worktrees-header";
  const wtTitle = document.createElement("strong");
  wtTitle.textContent = "Worktrees";
  wtHeader.appendChild(wtTitle);
  const wtHint = document.createElement("span");
  wtHint.className = "sandbox-worktrees-hint";
  wtHint.textContent = "per-run git worktrees (runs/ directory) — clear one to reclaim its disk space";
  wtHeader.appendChild(wtHint);
  const clearAllBtn = document.createElement("button");
  clearAllBtn.type = "button";
  clearAllBtn.className = "ghost danger";
  clearAllBtn.textContent = "Clear all";
  clearAllBtn.addEventListener("click", () => clearAllWorktrees(sb));
  wtHeader.appendChild(clearAllBtn);

  const wtTable = document.createElement("table");
  wtTable.className = "prs-table sandbox-worktrees-table";
  const wtHead = document.createElement("thead");
  const wtHeadRow = document.createElement("tr");
  for (const h of ["Run", "Branch", "Head", "Size", "State", ""]) {
    const th = document.createElement("th");
    th.scope = "col";
    th.textContent = h;
    wtHeadRow.appendChild(th);
  }
  wtHead.appendChild(wtHeadRow);
  wtTable.appendChild(wtHead);
  const wtBody = document.createElement("tbody");
  wtBody.className = "sandbox-worktrees-list";
  wtTable.appendChild(wtBody);

  const cwtHeader = document.createElement("div");
  cwtHeader.className = "sandbox-worktrees-header sandbox-chat-worktrees-header";
  const cwtTitle = document.createElement("strong");
  cwtTitle.textContent = "Chat worktrees";
  cwtHeader.appendChild(cwtTitle);
  const cwtHint = document.createElement("span");
  cwtHint.className = "sandbox-worktrees-hint";
  cwtHint.textContent = "per-chat-session git worktrees (worktrees/ directory) — created by the local_git_worktree tool";
  cwtHeader.appendChild(cwtHint);

  const cwtTable = document.createElement("table");
  cwtTable.className = "prs-table sandbox-worktrees-table sandbox-chat-worktrees-table";
  const cwtHead = document.createElement("thead");
  const cwtHeadRow = document.createElement("tr");
  for (const h of ["Session", "Repo", "Branch", "Head", "Size", "State", ""]) {
    const th = document.createElement("th");
    th.scope = "col";
    th.textContent = h;
    cwtHeadRow.appendChild(th);
  }
  cwtHead.appendChild(cwtHeadRow);
  cwtTable.appendChild(cwtHead);
  const cwtBody = document.createElement("tbody");
  cwtBody.className = "sandbox-chat-worktrees-list";
  cwtTable.appendChild(cwtBody);

  td.appendChild(reposTable);
  td.appendChild(form);
  td.appendChild(wtHeader);
  td.appendChild(wtTable);
  td.appendChild(cwtHeader);
  td.appendChild(cwtTable);
  td.appendChild(status);
  td.appendChild(diffHost);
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
    td.colSpan = 6;
    td.textContent = `Could not load repos: ${err.message}`;
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
}

const PULL_TIMEOUT_MS = 150000;

function pullKey(sb, dest) {
  return `${sb.id}:${dest}`;
}

function paintPullButton(btn, state) {
  btn.classList.remove("is-busy", "is-done", "is-error");
  btn.textContent = "";
  if (!state || state.phase === "idle") {
    btn.textContent = "Pull";
    btn.disabled = false;
    btn.title = "Reset this repo to a clean state of its remote branch (discards local changes and untracked files)";
    return;
  }
  const label = document.createElement("span");
  if (state.phase === "pulling") {
    btn.classList.add("is-busy");
    btn.disabled = true;
    label.textContent = "Pulling";
  } else if (state.phase === "done") {
    btn.classList.add("is-done");
    btn.disabled = false;
    label.textContent = state.head ? `✓ ${state.head}` : "✓ Clean";
    btn.title = state.detail || "";
  } else {
    btn.classList.add("is-error");
    btn.disabled = false;
    label.textContent = "Failed";
    btn.title = state.detail || "";
  }
  btn.appendChild(label);
}

function applyPullState(sb, dest, btn) {
  paintPullButton(btn, pullState.get(pullKey(sb, dest)));
}

function renderRepos(tbody, sb, repos) {
  tbody.textContent = "";
  if (!repos.length) {
    const tr = document.createElement("tr");
    tr.className = "sandbox-repos-empty";
    const td = document.createElement("td");
    td.colSpan = 6;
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
    const headTd = document.createElement("td");
    headTd.className = "sandbox-repo-head";
    headTd.textContent = r.commit || "—";
    if (r.commit) headTd.title = r.commit;
    tr.appendChild(headTd);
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
    const diffBtn = document.createElement("button");
    diffBtn.type = "button";
    diffBtn.className = "ghost";
    diffBtn.textContent = "Diff";
    diffBtn.addEventListener("click", () => toggleRepoDiff(sb, r.dest));
    const pullBtn = document.createElement("button");
    pullBtn.type = "button";
    pullBtn.className = "ghost sandbox-pull-btn";
    applyPullState(sb, r.dest, pullBtn);
    pullBtn.addEventListener("click", () => pullRepo(sb, r.dest, r.branch, pullBtn));
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "ghost danger";
    delBtn.textContent = "Delete";
    delBtn.addEventListener("click", () => deleteRepo(sb, r.dest));
    actionsTd.appendChild(diffBtn);
    actionsTd.appendChild(pullBtn);
    actionsTd.appendChild(delBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
  }
}

function diffHostEl(sb) {
  return document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-diff-host`,
  );
}

function diffLineClass(prefix) {
  return prefix === "+" ? "diff-add" : prefix === "-" ? "diff-del" : "diff-ctx";
}

function renderRepoDiff(host, sb, dest, d) {
  host.textContent = "";
  const header = document.createElement("div");
  header.className = "sandbox-diff-header";
  const title = document.createElement("strong");
  title.textContent = `Diff: ${dest}`;
  header.appendChild(title);
  const stats = document.createElement("span");
  stats.className = "sandbox-diff-stats";
  const s = d && d.stats;
  stats.textContent = s ? `base ${d.base || "HEAD"} — ${s.files} file(s) +${s.added} -${s.deleted}` : "";
  header.appendChild(stats);
  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "ghost";
  dlBtn.textContent = "Download patch";
  dlBtn.addEventListener("click", () => downloadRepoDiff(sb, dest));
  header.appendChild(dlBtn);
  host.appendChild(header);

  const files = (d && Array.isArray(d.files) ? d.files : []);
  if (!files.length) {
    const p = document.createElement("p");
    p.className = "sandbox-diff-empty";
    p.textContent = `No changes against base ${d && d.base ? d.base : "HEAD"}.`;
    host.appendChild(p);
  }
  for (const f of files) {
    const fileDiv = document.createElement("div");
    fileDiv.className = "sandbox-diff-file";
    const head = document.createElement("div");
    head.className = "sandbox-diff-file-head";
    const code = document.createElement("code");
    code.textContent = f.path;
    head.appendChild(code);
    const meta = document.createElement("span");
    meta.className = "sandbox-diff-file-meta";
    meta.textContent = `${f.status} +${f.added} -${f.deleted}`;
    head.appendChild(meta);
    fileDiv.appendChild(head);
    const pre = document.createElement("pre");
    pre.className = "sandbox-diff-hunks";
    for (const h of f.hunks || []) {
      const hSpan = document.createElement("span");
      hSpan.className = "sandbox-diff-hunk-header";
      hSpan.textContent = h.header;
      pre.appendChild(hSpan);
      for (const l of h.lines || []) {
        const lSpan = document.createElement("span");
        lSpan.className = `sandbox-diff-line ${diffLineClass(l.prefix)}`;
        lSpan.textContent = `${l.prefix}${l.text}`;
        pre.appendChild(lSpan);
      }
    }
    fileDiv.appendChild(pre);
    host.appendChild(fileDiv);
  }
  if (d && d.truncated) {
    const p = document.createElement("p");
    p.className = "prs-status";
    p.dataset.state = "error";
    p.textContent = "Diff truncated at the server cap.";
    host.appendChild(p);
  }
}

async function toggleRepoDiff(sb, dest) {
  const host = diffHostEl(sb);
  if (!host) return;
  if (host.dataset.open === dest) {
    host.textContent = "";
    host.hidden = true;
    delete host.dataset.open;
    return;
  }
  host.dataset.open = dest;
  host.hidden = false;
  host.textContent = "";
  const loading = document.createElement("p");
  loading.className = "prs-status";
  loading.textContent = `Loading diff for ${dest}…`;
  host.appendChild(loading);
  try {
    const d = await apiFetch(`${reposPath(sb.id)}/${encodeURIComponent(dest)}/diff`, "GET");
    renderRepoDiff(host, sb, dest, d);
  } catch (err) {
    host.textContent = "";
    const p = document.createElement("p");
    p.className = "prs-status";
    p.dataset.state = "error";
    p.textContent = `Could not load diff: ${err.message}`;
    host.appendChild(p);
  }
}

async function downloadRepoDiff(sb, dest) {
  try {
    const resp = await fetch(`${reposPath(sb.id)}/${encodeURIComponent(dest)}/diff?format=patch`, {
      credentials: "same-origin",
      cache: "no-store",
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const text = await resp.text();
    const blob = new Blob([text], { type: "application/x-patch;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${dest}.patch`;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch (err) {
    setDetailStatus(sb, `Could not download patch: ${err.message}`, true);
  }
}

async function refreshWorktrees(sb) {
  const tbody = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-worktrees-list`,
  );
  if (!tbody) return;
  try {
    const body = await apiFetch(worktreesPath(sb.id), "GET");
    renderWorktrees(tbody, sb, (body && body.data) || []);
  } catch (err) {
    tbody.textContent = "";
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 6;
    td.textContent = `Could not load worktrees: ${err.message}`;
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
}

function renderWorktrees(tbody, sb, list) {
  tbody.textContent = "";
  if (!list.length) {
    const tr = document.createElement("tr");
    tr.className = "sandbox-worktrees-empty";
    const td = document.createElement("td");
    td.colSpan = 6;
    td.textContent = "No run worktrees — runs attached to this sandbox execute in runs/<run id>.";
    tr.appendChild(td);
    tbody.appendChild(tr);
    return;
  }
  for (const w of list) {
    const tr = document.createElement("tr");
    const runTd = document.createElement("td");
    const code = document.createElement("code");
    code.textContent = String(w.run_id || "").slice(0, 8);
    code.title = w.path || "";
    runTd.appendChild(code);
    tr.appendChild(runTd);
    const branchTd = document.createElement("td");
    branchTd.textContent = w.branch || "—";
    tr.appendChild(branchTd);
    const headTd = document.createElement("td");
    headTd.textContent = w.head || "—";
    tr.appendChild(headTd);
    const sizeTd = document.createElement("td");
    sizeTd.textContent = w.size_bytes == null ? "unknown" : fmtSize(w.size_bytes);
    tr.appendChild(sizeTd);
    const stateTd = document.createElement("td");
    stateTd.textContent = w.dirty ? "dirty" : "clean";
    tr.appendChild(stateTd);
    const actionsTd = document.createElement("td");
    actionsTd.className = "sandbox-actions-cell";
    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "ghost danger";
    clearBtn.textContent = "Clear";
    clearBtn.title = "Remove this run worktree (local git worktree remove --force)";
    clearBtn.addEventListener("click", () => clearWorktree(sb, w.run_id));
    actionsTd.appendChild(clearBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
  }
}

async function clearWorktree(sb, runId) {
  const ok = await window.nagentConfirm(
    `Clear the run worktree ${runId}? Its files under runs/ are removed (the run row keeps its diff metadata).`,
    { confirmLabel: "Clear" },
  );
  if (!ok) return;
  setDetailStatus(sb, "Clearing worktree…");
  try {
    await apiFetch(`${worktreesPath(sb.id)}/${encodeURIComponent(runId)}`, "DELETE");
    await refreshWorktrees(sb);
    setDetailStatus(sb, "Worktree cleared.");
  } catch (err) {
    setDetailStatus(sb, `Could not clear worktree: ${err.message}`, true);
  }
}

async function refreshChatWorktrees(sb) {
  const tbody = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-chat-worktrees-list`,
  );
  if (!tbody) return;
  try {
    const body = await apiFetch(chatWorktreesPath(sb.id), "GET");
    renderChatWorktrees(tbody, sb, (body && body.data) || []);
  } catch (err) {
    tbody.textContent = "";
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 7;
    td.textContent = `Could not load chat worktrees: ${err.message}`;
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
}

function renderChatWorktrees(tbody, sb, list) {
  tbody.textContent = "";
  if (!list.length) {
    const tr = document.createElement("tr");
    tr.className = "sandbox-worktrees-empty";
    const td = document.createElement("td");
    td.colSpan = 7;
    td.textContent = "No chat worktrees — the local_git_worktree tool creates one per chat session under worktrees/<session id>.";
    tr.appendChild(td);
    tbody.appendChild(tr);
    return;
  }
  for (const w of list) {
    const tr = document.createElement("tr");
    const sessionTd = document.createElement("td");
    const code = document.createElement("code");
    const title = w.title && String(w.title).trim();
    code.textContent = title || String(w.session_id || "").slice(0, 8);
    code.title = title
      ? `${w.session_id} — ${w.path || ""}`
      : w.path || "";
    sessionTd.appendChild(code);
    tr.appendChild(sessionTd);
    const destTd = document.createElement("td");
    destTd.textContent = w.dest || "—";
    tr.appendChild(destTd);
    const branchTd = document.createElement("td");
    branchTd.textContent = w.branch || "—";
    tr.appendChild(branchTd);
    const headTd = document.createElement("td");
    headTd.textContent = w.head || "—";
    tr.appendChild(headTd);
    const sizeTd = document.createElement("td");
    sizeTd.textContent = w.size_bytes == null ? "unknown" : fmtSize(w.size_bytes);
    tr.appendChild(sizeTd);
    const stateTd = document.createElement("td");
    stateTd.textContent = w.dirty ? "dirty" : "clean";
    tr.appendChild(stateTd);
    const actionsTd = document.createElement("td");
    actionsTd.className = "sandbox-actions-cell";
    const clearBtn = document.createElement("button");
    clearBtn.type = "button";
    clearBtn.className = "ghost danger";
    clearBtn.textContent = "Remove";
    clearBtn.title = "Remove this chat worktree (local git worktree remove --force)";
    clearBtn.addEventListener("click", () => clearChatWorktree(sb, w.session_id));
    actionsTd.appendChild(clearBtn);
    tr.appendChild(actionsTd);
    tbody.appendChild(tr);
  }
}

async function clearChatWorktree(sb, sessionId) {
  const ok = await window.nagentConfirm(
    `Remove the chat worktree ${sessionId}? Its files under worktrees/ are removed; the chat session keeps its history.`,
    { confirmLabel: "Remove" },
  );
  if (!ok) return;
  setDetailStatus(sb, "Removing chat worktree…");
  try {
    await apiFetch(`${chatWorktreesPath(sb.id)}/${encodeURIComponent(sessionId)}`, "DELETE");
    await refreshChatWorktrees(sb);
    setDetailStatus(sb, "Chat worktree removed.");
  } catch (err) {
    setDetailStatus(sb, `Could not remove chat worktree: ${err.message}`, true);
  }
}

async function clearAllWorktrees(sb) {
  const ok = await window.nagentConfirm(
    `Clear ALL run worktrees of ${sb.name}? Every runs/<run id> directory is removed.`,
    { confirmLabel: "Clear all" },
  );
  if (!ok) return;
  setDetailStatus(sb, "Clearing all worktrees…");
  try {
    const body = await apiFetch(worktreesPath(sb.id), "GET");
    const list = (body && body.data) || [];
    for (const w of list) {
      await apiFetch(`${worktreesPath(sb.id)}/${encodeURIComponent(w.run_id)}`, "DELETE");
    }
    await refreshWorktrees(sb);
    setDetailStatus(sb, `Cleared ${list.length} worktree(s).`);
  } catch (err) {
    setDetailStatus(sb, `Could not clear worktrees: ${err.message}`, true);
  }
}

function setPullPhase(sb, dest, btn, phase, extra) {
  const key = pullKey(sb, dest);
  pullState.set(key, { phase, ...extra });
  paintPullButton(btn, pullState.get(key));
  if (phase === "done") {
    setTimeout(() => {
      if (pullState.get(key)?.phase !== "done") return;
      pullState.delete(key);
      const live = livePullBtn(sb, dest);
      if (live) paintPullButton(live, null);
    }, 6000);
  }
}

function livePullBtn(sb, dest) {
  const row = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-repos-list`,
  );
  if (!row) return null;
  for (const tr of row.querySelectorAll("tr")) {
    const code = tr.querySelector("td code");
    if (code && code.textContent === dest) return tr.querySelector(".sandbox-pull-btn");
  }
  return null;
}

async function pullRepo(sb, dest, branch, btn) {
  const target = branch ? `branch “${branch}”` : "its current branch";
  const ok = await window.nagentConfirm(
    `Reset ${dest} to a clean state of ${target}? Uncommitted changes, staged work and untracked files in ${sb.name}/git/${dest} will be lost, then the branch is pulled from the remote.`,
    { confirmLabel: "Pull" },
  );
  if (!ok) return;
  setPullPhase(sb, dest, btn, "pulling");
  const timer = setTimeout(() => {
    if (pullState.get(pullKey(sb, dest))?.phase !== "pulling") return;
    setPullPhase(sb, dest, btn, "error", { detail: `no response after ${PULL_TIMEOUT_MS / 1000}s` });
    if (btn.isConnected) setDetailStatus(sb, `Pull of ${dest} timed out.`, true);
  }, PULL_TIMEOUT_MS);
  try {
    const out = await apiFetch(
      `${reposPath(sb.id)}/${encodeURIComponent(dest)}/pull`,
      "POST",
      branch ? { branch } : {},
    );
    clearTimeout(timer);
    const failed = (out.steps || []).find((s) => !s.ok);
    if (failed) {
      const detail = (failed.stderr || failed.stdout || "").trim().slice(0, 400);
      setPullPhase(sb, dest, btn, "error", { detail: `${failed.argv}: ${detail}` });
      setDetailStatus(sb, `Pull of ${dest} failed at \`${failed.argv}\`: ${detail}`, true);
    } else {
      const before = out.before || "";
      const after = out.after || "";
      const detail = before && after && before !== after ? `${before} → ${after}` : after || "clean";
      setPullPhase(sb, dest, btn, "done", { head: after, detail: `${out.branch || "branch"} ${detail}` });
      setDetailStatus(sb, "");
    }
    await refreshRepos(sb);
  } catch (err) {
    clearTimeout(timer);
    setPullPhase(sb, dest, btn, "error", { detail: err.message });
    setDetailStatus(sb, `Could not pull ${dest}: ${err.message}`, true);
    await refreshRepos(sb);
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

async function refreshSandboxes() {
  const body = await apiFetch(LIST_PATH, "GET");
  sandboxes = (body && body.data) || [];
  renderList();
  renderPillOptions();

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
  const badge = $("chat-worktree-badge");
  if (badge && !enabled) badge.hidden = true;
  if (sel) sel.value = selectedId || "";
}

async function loadSessionSandbox() {
  const sid = await getServerSessionId();
  if (!sid) { selectedId = ""; renderPill(); renderWorktreeBadge(null); return; }
  if (cachedSessionId === sid) { void refreshWorktreeBadge(sid); return; }
  cachedSessionId = sid;
  try {
    const info = await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "GET");
    selectedId = (info && info.sandbox_id) || "";
  } catch (_e) {
    selectedId = "";
  }
  renderPill();
  void refreshWorktreeBadge(sid);
}

// Plan 1797899000000 W1 phase 3: small badge next to the sandbox
// pill showing the active chat worktree branch of the current
// session (tooltip = path · repo · head · dirty). Decorative — any
// failure keeps it hidden.
async function refreshWorktreeBadge(sid) {
  const badge = $("chat-worktree-badge");
  if (!badge) return;
  badge.hidden = true;
  badge.textContent = "";
  badge.title = "";
  if (!enabled || !sid) return;
  const sandboxId = selectedId || await currentSandboxIdForSend();
  if (!sandboxId) return;
  try {
    const body = await apiFetch(chatWorktreesPath(sandboxId), "GET");
    const list = (body && body.data) || [];
    const w = list.find((entry) => entry.session_id === sid);
    if (!w) return;
    badge.textContent = w.branch || "worktree";
    const parts = [w.path, w.dest && `repo ${w.dest}`, w.head, w.dirty ? "dirty" : ""]
      .filter(Boolean);
    badge.title = parts.join(" · ");
    badge.hidden = false;
  } catch (_e) {
    // The badge is decorative; a failed lookup leaves it hidden.
  }
}

async function persistSessionSandbox(idOrNull) {
  const sid = await getServerSessionId();
  if (!sid) return;
  await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "PATCH", {
    sandbox: idOrNull || null,
  });
  cachedSessionId = sid;
}

export async function currentSandboxIdForSend() {
  if (!enabled) return null;
  const sid = await getServerSessionId();
  if (!sid) return null;
  if (cachedSessionId !== sid) await loadSessionSandbox();
  return selectedId || null;
}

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
    // The worktree belongs to the session's sandbox binding; after
    // a switch, re-resolve the badge against the new sandbox (a
    // worktree left in the old one is not listed there and the
    // badge hides until the session points back at it).
    void refreshWorktreeBadge(cachedSessionId);
  });
  renderPillOptions();
  renderPill();
}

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
