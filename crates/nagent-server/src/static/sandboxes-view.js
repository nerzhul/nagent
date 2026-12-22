import { getServerSessionId, refreshSessionsFromServer } from "/static/chat/server-sync.js";
import { subscribeFeatures, feature, nagentFeatures } from "/static/chat/features.js";
import { CHAT_MODEL_KEY, loadSelectedModel } from "/static/chat-sessions.js";
import { lsGetSession } from "/static/chat/prefs.js";
import { activeSessionId } from "/static/chat/messages.js";
import { openDrawerRoot, closeDrawerRoot } from "/static/drawer.js";
import { isWired, markWired } from "/static/wired.js";
import { mode } from "/static/mode.js";
import { router } from "/static/router.js";
import { SandboxExplorer, renderSplitHunks } from "/static/sandbox-explorer.js";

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
const activeTab = new Map();  
let activeDrawer = null;      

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
  for (const h of ["Run", "Branch", "Head", "Size", ""]) {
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
  for (const h of ["Session", "Repo", "Branch", "Head", "Size", ""]) {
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

  const panelRepos = document.createElement("div");
  panelRepos.className = "sandbox-detail-panel";
  panelRepos.dataset.panel = "repos";
  panelRepos.appendChild(reposTable);
  panelRepos.appendChild(form);

  const panelRuns = document.createElement("div");
  panelRuns.className = "sandbox-detail-panel";
  panelRuns.dataset.panel = "runs";
  panelRuns.hidden = true;
  panelRuns.appendChild(wtHeader);
  panelRuns.appendChild(wtTable);

  const panelChat = document.createElement("div");
  panelChat.className = "sandbox-detail-panel";
  panelChat.dataset.panel = "chat";
  panelChat.hidden = true;
  panelChat.appendChild(cwtHeader);
  panelChat.appendChild(cwtTable);

  const tabBar = document.createElement("div");
  tabBar.className = "sandbox-detail-tabs";
  tabBar.setAttribute("role", "tablist");
  for (const t of [
    { id: "repos", label: "Repos" },
    { id: "runs", label: "Run worktrees" },
    { id: "chat", label: "Chat worktrees" },
  ]) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "sandbox-detail-tab";
    btn.dataset.tab = t.id;
    btn.setAttribute("role", "tab");
    btn.textContent = t.label;
    btn.addEventListener("click", () => selectDetailTab(sb, t.id));
    tabBar.appendChild(btn);
  }

  const rulesWrap = document.createElement("label");
  rulesWrap.className = "sandbox-rules-optout";
  const rulesCb = document.createElement("input");
  rulesCb.type = "checkbox";
  rulesCb.checked = sb.rules_opt_out !== true;
  rulesCb.title =
    "When checked, each clone's AGENTS.md is injected (fenced) into chat prompts for this sandbox";
  rulesCb.addEventListener("change", () => {
    void toggleRulesOptOut(sb, rulesCb.checked, rulesCb);
  });
  const rulesTxt = document.createElement("span");
  rulesTxt.textContent = "Inject each clone's AGENTS.md into chat prompts";
  rulesWrap.appendChild(rulesCb);
  rulesWrap.appendChild(rulesTxt);

  td.appendChild(tabBar);
  td.appendChild(rulesWrap);
  td.appendChild(panelRepos);
  td.appendChild(panelRuns);
  td.appendChild(panelChat);
  td.appendChild(status);
  tr.appendChild(td);
  applyDetailTab(tr, sb, activeTab.get(sb.id) || "repos");
  return tr;
}

function applyDetailTab(row, sb, tabId) {
  activeTab.set(sb.id, tabId);
  for (const btn of row.querySelectorAll(".sandbox-detail-tab")) {
    const on = btn.dataset.tab === tabId;
    btn.classList.toggle("active", on);
    btn.setAttribute("aria-selected", on ? "true" : "false");
  }
  for (const panel of row.querySelectorAll(".sandbox-detail-panel")) {
    panel.hidden = panel.dataset.panel !== tabId;
  }
}

function selectDetailTab(sb, tabId) {
  const row = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"]`,
  );
  if (!row) return;
  applyDetailTab(row, sb, tabId);
}

async function toggleRulesOptOut(sb, checked, cb) {
  try {
    await apiFetch(`${LIST_PATH}/${encodeURIComponent(sb.id)}`, "PATCH", {
      rules_opt_out: !checked,
    });
    sb.rules_opt_out = !checked;
    setDetailStatus(
      sb,
      checked
        ? "Project rules (AGENTS.md) will be injected for this sandbox."
        : "Project rules will not be injected for this sandbox.",
    );
  } catch (err) {
    cb.checked = sb.rules_opt_out !== true;
    setDetailStatus(sb, `Could not update: ${err.message}`, true);
  }
}

function setTabCount(sb, tabId, count) {
  const row = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"]`,
  );
  if (!row) return;
  const btn = row.querySelector(`.sandbox-detail-tab[data-tab="${tabId}"]`);
  if (!btn) return;
  const labels = { repos: "Repos", runs: "Run worktrees", chat: "Chat worktrees" };
  btn.textContent = count > 0 ? `${labels[tabId]} (${count})` : labels[tabId];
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
    const repos = (body && body.data) || [];
    renderRepos(tbody, sb, repos);
    setTabCount(sb, "repos", repos.length);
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
    const exploreBtn = document.createElement("button");
    exploreBtn.type = "button";
    exploreBtn.className = "ghost";
    exploreBtn.textContent = "Explore";
    exploreBtn.title = "Browse files with diff badges";
    exploreBtn.addEventListener("click", () => openExplorerDrawer(sb, r));
    actionsTd.appendChild(exploreBtn);
    const diffBtn = document.createElement("button");
    diffBtn.type = "button";
    diffBtn.className = "ghost";
    diffBtn.textContent = "Diff";
    diffBtn.title = "Open the diff of this clone in the side panel";
    diffBtn.addEventListener("click", () => openDiffDrawer(sb, {
      title: `Diff: ${r.dest}`,
      subtitle: `${r.branch || "HEAD"} @ ${r.commit || "—"}`,
      url: `${reposPath(sb.id)}/${encodeURIComponent(r.dest)}/diff`,
      patchUrl: `${reposPath(sb.id)}/${encodeURIComponent(r.dest)}/diff?format=patch`,
      patchName: `${r.dest}.patch`,
    }));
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

function diffLineClass(prefix) {
  return prefix === "+" ? "diff-add" : prefix === "-" ? "diff-del" : "diff-ctx";
}

function buildDiffCounts(added, deleted) {
  const addSpan = document.createElement("span");
  addSpan.className = added > 0 ? "diff-add" : "diff-count-zero";
  addSpan.textContent = `+${added}`;
  const delSpan = document.createElement("span");
  delSpan.className = deleted > 0 ? "diff-del" : "diff-count-zero";
  delSpan.textContent = ` -${deleted}`;
  return [addSpan, delSpan];
}

function buildDiffMeta(f) {
  const meta = document.createElement("span");
  meta.className = "sandbox-diff-file-meta";
  meta.appendChild(document.createTextNode(`${f.status} `));
  meta.append(...buildDiffCounts(f.added, f.deleted));
  return meta;
}

function renderDiffBody(
  host,
  d,
  download,
  commitUrl = null,
  publishUrl = null,
  resumeUrl = null,
  refresh = null,
) {
  host.textContent = "";
  const header = document.createElement("div");
  header.className = "sandbox-diff-header";
  // Toolbar zone: view toggle + stats on the left, the action buttons
  // grouped on the right — one row that never wraps; the stats
  // truncate instead of pushing the buttons around.
  const toolbar = document.createElement("div");
  toolbar.className = "sandbox-diff-toolbar";
  const stats = document.createElement("span");
  stats.className = "sandbox-diff-stats";
  const s = d && d.stats;
  if (s) {
    const base = d.base || "HEAD";
    stats.appendChild(
      document.createTextNode(
        `base ${base.slice(0, 8)} — ${s.files} file${s.files === 1 ? "" : "s"} `,
      ),
    );
    stats.title = `base ${base}`;
    stats.append(...buildDiffCounts(s.added, s.deleted));
  }
  let viewMode = "unified";
  const toggleBtn = document.createElement("button");
  toggleBtn.type = "button";
  toggleBtn.className = "ghost sandbox-diff-view-toggle";
  toggleBtn.textContent = "Side by side";
  toggleBtn.title = "Toggle unified / side-by-side diff";
  toolbar.appendChild(toggleBtn);
  toolbar.appendChild(stats);
  const actions = document.createElement("div");
  actions.className = "sandbox-diff-actions";
  const dlBtn = document.createElement("button");
  dlBtn.type = "button";
  dlBtn.className = "ghost";
  dlBtn.textContent = "Download patch";
  dlBtn.addEventListener("click", download);
  actions.appendChild(dlBtn);
  if (commitUrl) {
    const commitBtn = document.createElement("button");
    commitBtn.type = "button";
    commitBtn.className = "ghost";
    commitBtn.textContent = "Commit…";
    commitBtn.addEventListener("click", () => {
      openCommitDialog(
        commitUrl,
        (d && Array.isArray(d.files) ? d.files : []),
        host.closest(".drawer__panel"),
        refresh,
      );
    });
    actions.appendChild(commitBtn);
  }
  if (publishUrl) {
    const publishBtn = document.createElement("button");
    publishBtn.type = "button";
    publishBtn.className = "ghost";
    publishBtn.textContent = "Publish…";
    publishBtn.title = "Squash the session's work into one commit, rebase onto the upstream default branch, push and open a draft PR";
    publishBtn.addEventListener("click", () => {
      openPublishDialog(publishUrl, resumeUrl, host.closest(".drawer__panel"), refresh);
    });
    actions.appendChild(publishBtn);
  }
  toolbar.appendChild(actions);
  header.appendChild(toolbar);
  const hint = document.createElement("span");
  hint.className = "sandbox-diff-kbd-hint";
  hint.textContent = "j/k: navigate · a: toggle all";
  header.appendChild(hint);
  host.appendChild(header);

  const files = (d && Array.isArray(d.files) ? d.files : []);
  if (!files.length) {
    const p = document.createElement("p");
    p.className = "sandbox-diff-empty";
    p.textContent = `No changes against base ${d && d.base ? d.base : "HEAD"}.`;
    host.appendChild(p);
  }
  const collapseDefault = files.length > 3;
  for (const f of files) {
    const fileDiv = document.createElement("div");
    fileDiv.className = "sandbox-diff-file";
    if (collapseDefault) fileDiv.dataset.collapsed = "true";
    const head = document.createElement("div");
    head.className = "sandbox-diff-file-head";
    const code = document.createElement("code");
    code.textContent = f.path;
    head.appendChild(code);
    head.appendChild(buildDiffMeta(f));
    head.addEventListener("click", () => {
      const collapsed = fileDiv.dataset.collapsed === "true";
      fileDiv.dataset.collapsed = collapsed ? "false" : "true";
    });
    fileDiv.appendChild(head);
    const unifiedPre = document.createElement("pre");
    unifiedPre.className = "sandbox-diff-hunks";
    for (const h of f.hunks || []) {
      const hSpan = document.createElement("span");
      hSpan.className = "sandbox-diff-hunk-header";
      hSpan.textContent = h.header;
      unifiedPre.appendChild(hSpan);
      for (const l of h.lines || []) {
        const lSpan = document.createElement("span");
        lSpan.className = `sandbox-diff-line ${diffLineClass(l.prefix)}`;
        lSpan.textContent = `${l.prefix}${l.text}`;
        unifiedPre.appendChild(lSpan);
      }
    }
    const splitDiv = renderSplitHunks(f);
    splitDiv.style.display = "none";
    fileDiv.appendChild(unifiedPre);
    fileDiv.appendChild(splitDiv);
    host.appendChild(fileDiv);
  }
  toggleBtn.addEventListener("click", () => {
    viewMode = viewMode === "unified" ? "split" : "unified";
    toggleBtn.textContent = viewMode === "unified" ? "Side by side" : "Unified";
    for (const fd of host.querySelectorAll(".sandbox-diff-file")) {
      const u = fd.querySelector(".sandbox-diff-hunks");
      const s = fd.querySelector(".sandbox-diff-split");
      if (u) u.style.display = viewMode === "unified" ? "" : "none";
      if (s) s.style.display = viewMode === "split" ? "" : "none";
    }
  });
  if (d && d.truncated) {
    const p = document.createElement("p");
    p.className = "prs-status";
    p.dataset.state = "error";
    p.textContent = "Diff truncated at the server cap.";
    host.appendChild(p);
  }
}

// The usual LLM selector: the same model groups the chat picker uses
// (`nagentFeatures.llm_model_groups`), defaulting to the model the
// current chat session selected (per-session localStorage, global
// fallback).
function buildModelSelect() {
  const select = document.createElement("select");
  select.className = "commit-model-select";
  select.title = "Model used to draft the commit message";
  const groups = Array.isArray(nagentFeatures.llm_model_groups)
    ? nagentFeatures.llm_model_groups
    : [];
  const flat = [];
  for (const g of groups) {
    if (!Array.isArray(g.models) || g.models.length === 0) continue;
    const grp = document.createElement("optgroup");
    grp.label = g.label || g.provider || "";
    for (const m of g.models) {
      const fullId = m.full_id || m.id || "";
      const opt = document.createElement("option");
      opt.value = fullId;
      opt.textContent = m.id || "(unnamed)";
      grp.appendChild(opt);
      flat.push(fullId);
    }
    select.appendChild(grp);
  }
  if (!flat.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "(no models)";
    select.appendChild(opt);
    return select;
  }
  const saved = lsGetSession(CHAT_MODEL_KEY, activeSessionId()) || loadSelectedModel();
  select.value = flat.includes(saved) ? saved : flat[0];
  return select;
}

// The commit / publish form lives INSIDE the diff drawer as a side
// pane: the panel widens leftward and the pane slides over the diff
// (see the `.diff-side-open` / `.is-open` CSS transitions). Escape is
// intercepted on window capture so it closes the pane before the
// drawer's own document-capture handler closes the drawer.
function mountSidePane(panel, pane) {
  let closing = false;
  const close = () => {
    if (closing) return;
    closing = true;
    window.removeEventListener("keydown", onKey, true);
    // Fade the pane out in place first, then drop the grid split in
    // the same frame as the removal so the panel width transition
    // back is the only thing animating.
    pane.classList.remove("is-open");
    window.setTimeout(() => {
      pane.remove();
      panel.classList.remove("diff-side-open");
    }, 240);
  };
  const onKey = (e) => {
    if (e.key !== "Escape" || closing) return;
    // Self-heal if the drawer was destroyed out from under the pane.
    if (!pane.isConnected) {
      window.removeEventListener("keydown", onKey, true);
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    close();
  };
  pane._close = close;
  panel.appendChild(pane);
  panel.classList.add("diff-side-open");
  window.addEventListener("keydown", onKey, true);
  // Double rAF: let the initial (closed) styles paint before flipping,
  // or the browser skips the transition.
  requestAnimationFrame(() => requestAnimationFrame(() => pane.classList.add("is-open")));
  return close;
}

// The draft button fills the commit message textarea from a
// server-side LLM draft of the worktree patch; committing /
// publishing stays a separate explicit click.
function buildDraftButton(draftUrl, msgInput, status, modelSelect) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "ghost commit-draft-btn";
  btn.textContent = "Draft with LLM";
  btn.title = "Generate a commit message from the worktree diff with the selected LLM";
  btn.addEventListener("click", async () => {
    btn.disabled = true;
    status.dataset.state = "";
    status.textContent = "Drafting commit message…";
    try {
      const resp = await apiFetch(draftUrl, "POST", {
        model: modelSelect ? modelSelect.value || undefined : undefined,
      });
      const message = (resp.message || "").trim();
      if (!message) throw new Error("the model returned an empty message");
      msgInput.value = message;
      msgInput.dispatchEvent(new Event("input", { bubbles: true }));
      status.dataset.state = "ok";
      status.textContent = "Draft filled — edit it if needed.";
    } catch (e) {
      status.dataset.state = "error";
      status.textContent = `Draft failed: ${(e && e.message) || e}`;
    } finally {
      btn.disabled = false;
    }
  });
  return btn;
}

function openCommitDialog(commitUrl, files, ownerPanel, refresh) {
  const panel = document.createElement("div");
  panel.className = "sandbox-diff-side-pane";

  const head = document.createElement("header");
  head.className = "drawer__head";
  const titleEl = document.createElement("h2");
  titleEl.className = "drawer__title";
  titleEl.textContent = "Commit changes";
  head.appendChild(titleEl);
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "drawer__close";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.textContent = "×";
  head.appendChild(closeBtn);
  panel.appendChild(head);

  const body = document.createElement("div");
  body.className = "drawer__body";
  panel.appendChild(body);

  const fileList = document.createElement("div");
  fileList.className = "commit-file-list";
  const checkboxes = [];
  for (const f of files) {
    const label = document.createElement("label");
    label.className = "commit-file-row";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.value = f.path;
    checkboxes.push(cb);
    label.appendChild(cb);
    const pathSpan = document.createElement("code");
    pathSpan.textContent = f.path;
    label.appendChild(pathSpan);
    label.appendChild(buildDiffMeta(f));
    fileList.appendChild(label);
  }
  body.appendChild(fileList);

  const status = document.createElement("p");
  status.className = "prs-status";

  const msgInput = document.createElement("textarea");
  msgInput.className = "commit-message-input";
  msgInput.rows = 4;
  msgInput.placeholder = "feat: describe the change…";
  msgInput.maxLength = 2000;
  msgInput.setAttribute("aria-label", "Commit message");
  const modelSelect = buildModelSelect();
  const modelRow = document.createElement("div");
  modelRow.className = "commit-model-row";
  const modelLabel = document.createElement("span");
  modelLabel.className = "commit-model-label";
  modelLabel.textContent = "Model";
  modelRow.appendChild(modelLabel);
  modelRow.appendChild(modelSelect);
  body.appendChild(modelRow);

  const msgHead = document.createElement("div");
  msgHead.className = "commit-message-head";
  const msgTitle = document.createElement("span");
  msgTitle.className = "commit-message-title";
  msgTitle.textContent = "Commit message";
  msgHead.appendChild(msgTitle);
  msgHead.appendChild(
    buildDraftButton(
      `${commitUrl.replace(/\/commit$/, "/commit-message")}`,
      msgInput,
      status,
      modelSelect,
    ),
  );
  body.appendChild(msgHead);
  body.appendChild(msgInput);

  body.appendChild(status);

  const actions = document.createElement("div");
  actions.className = "commit-dialog-actions";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "ghost";
  cancelBtn.textContent = "Cancel";
  const commitBtn = document.createElement("button");
  commitBtn.type = "button";
  commitBtn.className = "ghost";
  commitBtn.textContent = "Commit";
  actions.appendChild(cancelBtn);
  actions.appendChild(commitBtn);
  body.appendChild(actions);

  let unmount = null;
  const close = () => {
    if (unmount) unmount();
    else panel.remove();
  };
  closeBtn.addEventListener("click", close);
  cancelBtn.addEventListener("click", close);

  commitBtn.addEventListener("click", async () => {
    const selected = checkboxes.filter((cb) => cb.checked).map((cb) => cb.value);
    const message = msgInput.value.trim();
    if (!selected.length) {
      status.dataset.state = "error";
      status.textContent = "Select at least one file.";
      return;
    }
    if (!message) {
      status.dataset.state = "error";
      status.textContent = "Commit message is required.";
      return;
    }
    commitBtn.disabled = true;
    status.dataset.state = "";
    status.textContent = "Committing…";
    try {
      const resp = await apiFetch(commitUrl, "POST", {
        files: selected,
        message,
      });
      status.dataset.state = "ok";
      status.textContent = `Committed ${resp.sha ? resp.sha.slice(0, 12) : ""}`;
      setTimeout(() => {
        close();
        refresh?.();
      }, 1200);
    } catch (err) {
      status.dataset.state = "error";
      status.textContent = `Commit failed: ${err.message}`;
      commitBtn.disabled = false;
    }
  });

  if (!ownerPanel) return;
  unmount = mountSidePane(ownerPanel, panel);
  msgInput.focus();
}

function openPublishDialog(publishUrl, resumeUrl, ownerPanel, refresh) {
  const panel = document.createElement("div");
  panel.className = "sandbox-diff-side-pane";

  const head = document.createElement("header");
  head.className = "drawer__head";
  const titleEl = document.createElement("h2");
  titleEl.className = "drawer__title";
  titleEl.textContent = "Publish worktree";
  head.appendChild(titleEl);
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "drawer__close";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.textContent = "×";
  head.appendChild(closeBtn);
  panel.appendChild(head);

  const body = document.createElement("div");
  body.className = "drawer__body";
  panel.appendChild(body);

  const info = document.createElement("p");
  info.className = "prs-status";
  info.textContent = "Squashes the session's commits into one, rebases onto the upstream default branch, pushes the branch and opens a draft PR. A rebase conflict parks the pipeline for the chat session to fix.";
  body.appendChild(info);

  const status = document.createElement("p");
  status.className = "prs-status";

  const msgInput = document.createElement("textarea");
  msgInput.className = "commit-message-input";
  msgInput.rows = 3;
  msgInput.placeholder = "feat: describe the change…";
  msgInput.maxLength = 2000;
  msgInput.setAttribute("aria-label", "Commit message");
  const modelSelect = buildModelSelect();
  const modelRow = document.createElement("div");
  modelRow.className = "commit-model-row";
  const modelLabel = document.createElement("span");
  modelLabel.className = "commit-model-label";
  modelLabel.textContent = "Model";
  modelRow.appendChild(modelLabel);
  modelRow.appendChild(modelSelect);
  body.appendChild(modelRow);

  const msgHead = document.createElement("div");
  msgHead.className = "commit-message-head";
  const msgTitle = document.createElement("span");
  msgTitle.className = "commit-message-title";
  msgTitle.textContent = "Commit message";
  msgHead.appendChild(msgTitle);
  msgHead.appendChild(
    buildDraftButton(
      `${publishUrl.replace(/\/publish$/, "/commit-message")}`,
      msgInput,
      status,
      modelSelect,
    ),
  );
  body.appendChild(msgHead);
  body.appendChild(msgInput);

  const branchLabel = document.createElement("label");
  branchLabel.className = "commit-message-label";
  branchLabel.textContent = "Branch (optional — empty keeps the current one)";
  const branchInput = document.createElement("input");
  branchInput.type = "text";
  branchInput.className = "commit-message-input";
  branchInput.maxLength = 256;
  branchLabel.appendChild(branchInput);
  body.appendChild(branchLabel);

  const titleLabel = document.createElement("label");
  titleLabel.className = "commit-message-label";
  titleLabel.textContent = "PR title (optional — defaults to the commit message first line)";
  const titleInput = document.createElement("input");
  titleInput.type = "text";
  titleInput.className = "commit-message-input";
  titleInput.maxLength = 256;
  titleLabel.appendChild(titleInput);
  body.appendChild(titleLabel);

  const bodyLabel = document.createElement("label");
  bodyLabel.className = "commit-message-label";
  bodyLabel.textContent = "PR body (optional)";
  const bodyInput = document.createElement("textarea");
  bodyInput.className = "commit-message-input";
  bodyInput.rows = 3;
  bodyInput.maxLength = 20000;
  bodyLabel.appendChild(bodyInput);
  body.appendChild(bodyLabel);

  body.appendChild(status);

  const resultBox = document.createElement("div");
  resultBox.className = "publish-result";
  resultBox.hidden = true;
  body.appendChild(resultBox);

  const conflictBox = document.createElement("div");
  conflictBox.style.display = "none";
  body.appendChild(conflictBox);

  const actions = document.createElement("div");
  actions.className = "commit-dialog-actions";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "ghost";
  cancelBtn.textContent = "Cancel";
  const publishBtn = document.createElement("button");
  publishBtn.type = "button";
  publishBtn.className = "ghost";
  publishBtn.textContent = "Publish";
  actions.appendChild(cancelBtn);
  actions.appendChild(publishBtn);
  body.appendChild(actions);

  let unmount = null;
  // Set after a successful publish: the diff below refreshes only
  // when the pane closes, so the reload never races the pipeline's
  // git work (a `git diff` issued mid-rebase just times out).
  let afterClose = null;
  const close = () => {
    const extra = afterClose;
    afterClose = null;
    if (unmount) unmount();
    else panel.remove();
    extra?.();
  };
  closeBtn.addEventListener("click", close);
  cancelBtn.addEventListener("click", close);

  const prTitle = () => titleInput.value.trim() || msgInput.value.trim().split("\n")[0].slice(0, 256);
  const prPayload = () => ({
    pr_title: prTitle(),
    pr_body: bodyInput.value.trim() || undefined,
    branch: branchInput.value.trim() || undefined,
  });

  const showPublished = (resp) => {
    conflictBox.style.display = "none";
    status.dataset.state = "";
    status.textContent = "";
    resultBox.textContent = "";
    resultBox.hidden = false;
    const row = document.createElement("div");
    row.className = "publish-result-row";
    const text = document.createElement("span");
    text.className = "publish-result-text";
    text.textContent = `Published — draft PR #${resp.pr_number ?? ""} opened`;
    const link = document.createElement("a");
    link.className = "publish-result-link";
    link.href = resp.pr_url || "#";
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    link.textContent = "Open draft PR ↗";
    row.append(text, link);
    resultBox.appendChild(row);
    publishBtn.disabled = true;
  };

  const showConflict = (resp) => {
    status.dataset.state = "error";
    status.textContent = resp.message || "Rebase conflict — resolve it in the chat session, then Resume.";
    conflictBox.textContent = "";
    conflictBox.style.display = "";
    const files = Array.isArray(resp.conflicted_files) ? resp.conflicted_files : [];
    if (files.length) {
      const list = document.createElement("ul");
      for (const f of files) {
        const li = document.createElement("li");
        const code = document.createElement("code");
        code.textContent = f;
        li.appendChild(code);
        list.appendChild(li);
      }
      conflictBox.appendChild(list);
    }
    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "ghost";
    copyBtn.textContent = "Copy chat prompt";
    copyBtn.addEventListener("click", () => {
      const prompt = `The publish pipeline parked on a rebase conflict in this worktree (${files.join(", ")}). Resolve the conflicts, run git rebase --continue, then tell me to resume the publish.`;
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(prompt).then(() => {
          copyBtn.textContent = "Copied";
        }, () => {
          copyBtn.textContent = "Copy failed";
        });
      }
    });
    conflictBox.appendChild(copyBtn);
    const resumeBtn = document.createElement("button");
    resumeBtn.type = "button";
    resumeBtn.className = "ghost";
    resumeBtn.textContent = "Resume";
    resumeBtn.addEventListener("click", async () => {
      resumeBtn.disabled = true;
      status.dataset.state = "";
      status.textContent = "Resuming…";
      try {
        const resp2 = await apiFetch(resumeUrl, "POST", prPayload());
        if (resp2 && resp2.status === "published") {
          showPublished(resp2);
          afterClose = refresh;
        } else if (resp2 && resp2.status === "conflict") {
          showConflict(resp2);
        } else {
          status.dataset.state = "error";
          status.textContent = `Unexpected response: ${JSON.stringify(resp2)}`;
        }
      } catch (err) {
        status.dataset.state = "error";
        status.textContent = `Resume failed: ${err.message}`;
      }
      resumeBtn.disabled = false;
    });
    conflictBox.appendChild(resumeBtn);
  };

  publishBtn.addEventListener("click", async () => {
    const message = msgInput.value.trim();
    if (!message) {
      status.dataset.state = "error";
      status.textContent = "Commit message is required.";
      return;
    }
    publishBtn.disabled = true;
    status.dataset.state = "";
    status.textContent = "Publishing…";
    try {
      const resp = await apiFetch(publishUrl, "POST", {
        message,
        ...prPayload(),
      });
      if (resp && resp.status === "published") {
        showPublished(resp);
        afterClose = refresh;
      } else if (resp && resp.status === "conflict") {
        showConflict(resp);
        publishBtn.disabled = false;
      } else {
        status.dataset.state = "error";
        status.textContent = `Unexpected response: ${JSON.stringify(resp)}`;
        publishBtn.disabled = false;
      }
    } catch (err) {
      status.dataset.state = "error";
      status.textContent = `Publish failed: ${err.message}`;
      publishBtn.disabled = false;
    }
  });

  if (!ownerPanel) return;
  unmount = mountSidePane(ownerPanel, panel);
  msgInput.focus();
}

async function downloadPatch(sb, url, name) {
  try {
    const resp = await fetch(url, {
      credentials: "same-origin",
      cache: "no-store",
    });
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const text = await resp.text();
    const blob = new Blob([text], { type: "application/x-patch;charset=utf-8" });
    const objectUrl = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = objectUrl;
    a.download = name;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    setTimeout(() => URL.revokeObjectURL(objectUrl), 1000);
  } catch (err) {
    setDetailStatus(sb, `Could not download patch: ${err.message}`, true);
  }
}

function closeActiveDrawer() {
  if (!activeDrawer) return;
  const state = activeDrawer;
  activeDrawer = null;
  document.removeEventListener("keydown", state.onKeydown, true);
  // A mounted commit / publish side pane owns a window-capture
  // Escape listener; unmount it so the listener never outlives the
  // drawer it was mounted in.
  const pane = state.overlay.querySelector(".sandbox-diff-side-pane");
  if (pane && typeof pane._close === "function") pane._close();
  if (state.onScroll && state.overlay) {
    const body = state.overlay.querySelector(".drawer__body");
    if (body) body.removeEventListener("scroll", state.onScroll);
  }
  closeDrawerRoot(state.overlay, { remove: true });
}

function makeDrawer(title, subtitle, opts = {}) {
  closeActiveDrawer();
  const overlay = document.createElement("div");
  overlay.className = "drawer";
  overlay.hidden = true;
  overlay.dataset.open = "false";
  const scrim = document.createElement("button");
  scrim.type = "button";
  scrim.className = "drawer__scrim";
  scrim.tabIndex = -1;
  scrim.setAttribute("aria-label", "Close");
  const panel = document.createElement("aside");
  panel.className = opts.wide ? "drawer__panel drawer__panel--wide" : "drawer__panel";
  panel.setAttribute("role", "dialog");
  panel.setAttribute("aria-modal", "true");
  panel.setAttribute("aria-label", title);

  const head = document.createElement("header");
  head.className = "drawer__head";
  const headMain = document.createElement("div");
  const titleEl = document.createElement("h2");
  titleEl.className = "drawer__title";
  titleEl.textContent = title;
  headMain.appendChild(titleEl);
  if (subtitle) {
    const subEl = document.createElement("p");
    subEl.className = "drawer__subtitle";
    subEl.textContent = subtitle;
    headMain.appendChild(subEl);
  }
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "drawer__close";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.textContent = "×";
  head.append(headMain, closeBtn);
  panel.appendChild(head);

  const body = document.createElement("div");
  body.className = opts.bodyClass
    ? `drawer__body ${opts.bodyClass}`
    : "drawer__body";
  panel.appendChild(body);

  const state = { overlay, onKeydown: null, onScroll: null };
  let currentFileIndex = -1;
  let scrollTimer = null;
  let programmaticScroll = false;

  function syncCurrentFileIndex() {
    const files = overlay.querySelectorAll(".sandbox-diff-file");
    if (!files.length) { currentFileIndex = -1; return; }
    const paddingTop = parseFloat(getComputedStyle(body).paddingTop) || 0;
    const threshold = body.getBoundingClientRect().top + paddingTop + 8;
    currentFileIndex = -1;
    for (let i = 0; i < files.length; i++) {
      if (files[i].getBoundingClientRect().top <= threshold) currentFileIndex = i;
    }
  }

  const onScroll = () => {
    if (programmaticScroll) return;
    if (scrollTimer) clearTimeout(scrollTimer);
    scrollTimer = setTimeout(syncCurrentFileIndex, 100);
  };

  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeActiveDrawer();
      return;
    }
    const diffFiles = overlay.querySelectorAll(".sandbox-diff-file");
    if (!diffFiles.length) return;
    if (e.target.tagName === "INPUT" || e.target.tagName === "TEXTAREA") return;

    if (e.key === "j" || e.key === "k") {
      e.preventDefault();
      const files = Array.from(diffFiles);
      if (currentFileIndex < 0) syncCurrentFileIndex();
      currentFileIndex = e.key === "j"
        ? Math.min(currentFileIndex + 1, files.length - 1)
        : Math.max(currentFileIndex - 1, 0);
      const target = files[currentFileIndex];
      if (target) {
        target.dataset.collapsed = "false";
        programmaticScroll = true;
        target.scrollIntoView({ block: "start", behavior: "auto" });
        setTimeout(() => { programmaticScroll = false; }, 150);
      }
    }

    if (e.key === "a") {
      e.preventDefault();
      const anyCollapsed = Array.from(diffFiles).some(
        (f) => f.dataset.collapsed === "true",
      );
      for (const f of diffFiles) {
        f.dataset.collapsed = anyCollapsed ? "false" : "true";
      }
    }
  };
  state.onKeydown = onKeydown;
  state.onScroll = onScroll;
  scrim.addEventListener("click", closeActiveDrawer);
  closeBtn.addEventListener("click", closeActiveDrawer);
  document.addEventListener("keydown", onKeydown, true);
  body.addEventListener("scroll", onScroll, { passive: true });

  overlay.appendChild(scrim);
  overlay.appendChild(panel);
  document.body.appendChild(overlay);
  openDrawerRoot(overlay);
  activeDrawer = state;
  return { body, panel, overlay };
}

function openDiffDrawer(sb, { title, subtitle, url, patchUrl, patchName, commitUrl = null, publishUrl = null, resumeUrl = null }) {
  const { body } = makeDrawer(title, subtitle, {
    wide: true,
    bodyClass: "sandbox-diff-drawer-body",
  });
  const loading = document.createElement("p");
  loading.className = "prs-status";
  loading.textContent = "Loading diff…";
  body.appendChild(loading);

  const load = () => {
    apiFetch(url, "GET")
      .then((d) => {
        renderDiffBody(
          body,
          d,
          () => downloadPatch(sb, patchUrl, patchName),
          commitUrl,
          publishUrl,
          resumeUrl,
          load,
        );
      })
      .catch((err) => {
        body.textContent = "";
        const p = document.createElement("p");
        p.className = "prs-status";
        p.dataset.state = "error";
        p.textContent = `Could not load diff: ${err.message}`;
        body.appendChild(p);
      });
  };
  load();
}

function openExplorerDrawer(sb, repo) {
  const { body } = makeDrawer(
    `Explore: ${repo.dest}`,
    `${repo.branch || "HEAD"} @ ${repo.commit || "—"}`,
    { wide: true, bodyClass: "sandbox-explorer-drawer-body" },
  );
  body.style.padding = "0";
  body.style.overflow = "hidden";
  const explorer = new SandboxExplorer(body, {
    baseUrl: `${reposPath(sb.id)}/${encodeURIComponent(repo.dest)}`,
    onOpenInChat: (path) => {
      const input = document.getElementById("chat-input");
      if (input) {
        input.value = `@file:${path} ` + input.value;
        input.focus();
      }
      closeActiveDrawer();
      document.getElementById("mode-discussion-btn")?.click();
    },
  });
    explorer.load();
  }

function openCheckpointsDrawer(sb, w) {
  const label = (w.title && String(w.title).trim()) || String(w.session_id || "").slice(0, 8);
  const { body } = makeDrawer(`Checkpoints: ${w.dest}`, label);
  const loading = document.createElement("p");
  loading.className = "prs-status";
  loading.textContent = "Loading checkpoints…";
  body.appendChild(loading);
  apiFetch(`${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/checkpoints`, "GET")
    .then((out) => renderCheckpoints(body, sb, w, (out && out.data) || []))
    .catch((err) => {
      body.textContent = "";
      const p = document.createElement("p");
      p.className = "prs-status";
      p.dataset.state = "error";
      p.textContent = `Could not load checkpoints: ${err.message}`;
      body.appendChild(p);
    });
}

function renderCheckpoints(body, sb, w, list) {
  body.textContent = "";
  if (!list.length) {
    const p = document.createElement("p");
    p.className = "sandbox-diff-empty";
    p.textContent =
      "No checkpoints yet — the tool loop commits one before each agent write round on this worktree.";
    body.appendChild(p);
    return;
  }
  const ul = document.createElement("ul");
  ul.className = "sandbox-checkpoints";
  for (const c of list) {
    const li = document.createElement("li");
    li.className = "sandbox-checkpoint";
    const code = document.createElement("code");
    code.textContent = c.short || String(c.sha || "").slice(0, 8);
    code.title = c.sha || "";
    li.appendChild(code);
    const meta = document.createElement("span");
    meta.className = "sandbox-checkpoint-meta";
    const when = c.time ? new Date(c.time * 1000) : null;
    meta.textContent =
      `${c.message || "checkpoint"}${when ? ` · ${fmtDate(when.toISOString())}` : ""}`;
    li.appendChild(meta);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "ghost danger";
    btn.textContent = "Restore";
    btn.title = "Reset the worktree to this checkpoint (commits after it are discarded)";
    btn.addEventListener("click", () => restoreCheckpoint(sb, w, c, btn));
    li.appendChild(btn);
    ul.appendChild(li);
  }
  body.appendChild(ul);
}

async function restoreCheckpoint(sb, w, c, btn) {
  const ok = await window.nagentConfirm(
    `Restore the chat worktree to checkpoint ${c.short || String(c.sha || "").slice(0, 8)}? ` +
      "Commits made after it are discarded — the worktree goes back to this state.",
    { confirmLabel: "Restore" },
  );
  if (!ok) return;
  btn.disabled = true;
  try {
    await apiFetch(
      `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/checkpoints/restore`,
      "POST",
      { sha: c.sha },
    );
    setDetailStatus(sb, `Worktree restored to ${c.short || String(c.sha || "").slice(0, 8)}.`);
    closeActiveDrawer();
    await refreshChatWorktrees(sb);
  } catch (err) {
    btn.disabled = false;
    setDetailStatus(sb, `Could not restore checkpoint: ${err.message}`, true);
  }
}

async function refreshWorktrees(sb) {
  const tbody = document.querySelector(
    `tr.sandbox-detail-row[data-id="${CSS.escape(sb.id)}"] .sandbox-worktrees-list`,
  );
  if (!tbody) return;
  try {
    const body = await apiFetch(worktreesPath(sb.id), "GET");
    const list = (body && body.data) || [];
    renderWorktrees(tbody, sb, list);
    setTabCount(sb, "runs", list.length);
  } catch (err) {
    tbody.textContent = "";
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 5;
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
    td.colSpan = 5;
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
    const list = (body && body.data) || [];
    renderChatWorktrees(tbody, sb, list);
    setTabCount(sb, "chat", list.length);
  } catch (err) {
    tbody.textContent = "";
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 6;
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
    td.colSpan = 6;
    td.textContent = "No chat worktrees — the local_git_worktree tool creates one per chat session under worktrees/<session id>.";
    tr.appendChild(td);
    tbody.appendChild(tr);
    return;
  }
  for (const w of list) {
    const tr = document.createElement("tr");
    const sessionTd = document.createElement("td");
    const sessionLink = document.createElement("button");
    sessionLink.type = "button";
    sessionLink.className = "sandbox-session-link";
    const title = w.title && String(w.title).trim();
    sessionLink.textContent = title || String(w.session_id || "").slice(0, 8);
    sessionLink.title = title
      ? `${w.session_id} — open this chat session`
      : `Open this chat session (${w.session_id})`;
    sessionLink.addEventListener("click", () => openChatSession(w.session_id));
    sessionTd.appendChild(sessionLink);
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
    const actionsTd = document.createElement("td");
    actionsTd.className = "sandbox-actions-cell";
    const diffBtn = document.createElement("button");
    diffBtn.type = "button";
    diffBtn.className = "ghost";
    diffBtn.textContent = "Diff";
    diffBtn.title = "Open the worktree diff (session changes vs its creation commit) in the side panel";
    diffBtn.addEventListener("click", () => openDiffDrawer(sb, {
      title: `Diff: ${w.dest} @ ${w.branch || "worktree"}`,
      subtitle: title || String(w.session_id || "").slice(0, 8),
      url: `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/diff`,
      patchUrl: `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/diff?format=patch`,
      patchName: `${w.dest}-chat-worktree.patch`,
      commitUrl: `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/commit`,
      publishUrl: `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/publish`,
      resumeUrl: `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/publish/resume`,
    }));
    actionsTd.appendChild(diffBtn);
    const syncBtn = document.createElement("button");
    syncBtn.type = "button";
    syncBtn.className = "ghost sandbox-sync-btn";
    syncBtn.textContent = "Sync";
    syncBtn.title = "Fetch the clone's origin and rebase this worktree onto the fresh upstream";
    syncBtn.addEventListener("click", () => syncChatWorktree(sb, w, syncBtn));
    actionsTd.appendChild(syncBtn);
    const cpBtn = document.createElement("button");
    cpBtn.type = "button";
    cpBtn.className = "ghost";
    cpBtn.textContent = "Checkpoints";
    cpBtn.title = "List the checkpoint commits of this worktree and restore one";
    cpBtn.addEventListener("click", () => openCheckpointsDrawer(sb, w));
    actionsTd.appendChild(cpBtn);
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

async function openChatSession(sessionId) {
  try {
    await refreshSessionsFromServer();
  } catch (_e) {
  }
  mode.show("discussion", sessionId);
}

async function syncChatWorktree(sb, w, btn) {
  const label = (w.title && String(w.title).trim()) || String(w.session_id || "").slice(0, 8);
  const ok = await window.nagentConfirm(
    `Fetch + rebase the chat worktree “${label}” onto ${w.dest}@${w.branch || "HEAD"}? ` +
      "If the rebase conflicts it stops mid-conflict — resolve it in the chat session " +
      "(open the session link in this row; `git rebase --continue` / `--abort` are allowed there), " +
      "or remove the worktree.",
    { confirmLabel: "Sync" },
  );
  if (!ok) return;
  btn.disabled = true;
  setDetailStatus(sb, "Syncing worktree…");
  try {
    const out = await apiFetch(
      `${chatWorktreesPath(sb.id)}/${encodeURIComponent(w.session_id)}/sync`,
      "POST",
      {},
    );
    if (out && out.ok) {
      setDetailStatus(sb, out.message || "Worktree synced.");
    } else if (out && out.conflict) {
      const files = Array.isArray(out.conflicted_files)
        ? out.conflicted_files.join(", ")
        : "";
      setDetailStatus(
        sb,
        `${out.message || "Rebase stopped on a conflict."}${files ? ` Files: ${files}.` : ""} Open the session to fix it.`,
        true,
      );
    } else {
      setDetailStatus(sb, (out && out.message) || "Sync failed.", true);
    }
    await refreshChatWorktrees(sb);
  } catch (err) {
    setDetailStatus(sb, `Could not sync worktree: ${err.message}`, true);
  } finally {
    btn.disabled = false;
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
  renderPill();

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

function renderSandboxMenu() {
  const menu = $("chat-sandbox-menu");
  if (!menu) return;
  menu.textContent = "";
  const mk = (id, label, active) => {
    const li = document.createElement("li");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.setAttribute("role", "menuitemradio");
    btn.setAttribute("aria-checked", active ? "true" : "false");
    btn.className = "chat-header-menu-item";
    if (active) btn.classList.add("is-active");
    const name = document.createElement("span");
    name.className = "chat-header-menu-name";
    name.textContent = label;
    btn.appendChild(name);
    btn.addEventListener("click", () => {
      closeSandboxMenu();
      void pickSandbox(id);
    });
    li.appendChild(btn);
    menu.appendChild(li);
  };
  mk("", "No sandbox", !selectedId);
  for (const sb of sandboxes) mk(sb.id, sb.name, sb.id === selectedId);
}

function closeSandboxMenu() {
  const menu = $("chat-sandbox-menu");
  const btn = $("chat-sandbox-btn");
  if (menu) menu.hidden = true;
  if (btn) btn.setAttribute("aria-expanded", "false");
}

async function pickSandbox(id) {
  selectedId = id || "";
  renderPill();
  try {
    await persistSessionSandbox(selectedId || null);
  } catch (err) {
    setStatus(`Could not attach the sandbox to this session: ${err.message}`, true);
  }
  void syncWorktreeState(cachedSessionId);
}

function renderPill() {
  const wrap = $("chat-sandbox-wrap");
  if (wrap) wrap.hidden = !enabled;
  const btn = $("chat-sandbox-btn");
  if (btn) {
    const active = sandboxes.find((s) => s.id === selectedId);
    btn.title = enabled
      ? active
        ? `Sandbox: ${active.name}`
        : "No sandbox"
      : "";
    btn.classList.toggle("chat-icon-btn--active", Boolean(active));
  }
  renderSandboxMenu();
}

async function loadSessionSandbox() {
  const sid = await getServerSessionId();
  if (!sid) { selectedId = ""; renderPill(); syncWorktreeState(null); return; }
  if (cachedSessionId === sid) { void syncWorktreeState(sid); return; }
  cachedSessionId = sid;
  try {
    const info = await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "GET");
    if (pendingPersistCount > 0 || persistingSid === sid) return;
    selectedId = (info && info.sandbox_id) || "";
  } catch (_e) {
    if (pendingPersistCount > 0 || persistingSid === sid) return;
    selectedId = "";
  }
  renderPill();
  void syncWorktreeState(sid);
}

/// Hand the worktree state of the current session to the chat side
/// panel (chat-explorer-panel.js): it follows the session — panel open
/// on the worktree when one exists, closed when none does — and its
/// header Diff button visibility.
async function syncWorktreeState(sid) {
  if (!enabled || !sid) {
    notifyExplorerWorktree(false, sid);
    return;
  }
  const sandboxId = selectedId || await currentSandboxIdForSend();
  if (!sandboxId) {
    notifyExplorerWorktree(false, sid);
    return;
  }
  let hasWorktree = false;
  try {
    const body = await apiFetch(chatWorktreesPath(sandboxId), "GET");
    const list = (body && body.data) || [];
    hasWorktree = Boolean(list.find((entry) => entry.session_id === sid));
  } catch (_e) {
  }
  notifyExplorerWorktree(hasWorktree, sid);
}

/// Hand the worktree state to the chat side panel (chat-explorer-panel.js):
/// the first time a session's worktree is seen active, the explorer
/// panel auto-opens once so the project tree is immediately visible.
function notifyExplorerWorktree(hasWorktree, sid) {
  window.nagentChatExplorer?.notifyWorktreeState({ hasWorktree, sid });
}

async function openChatWorktreeDiff() {
  if (!enabled) return false;
  const sid = await getServerSessionId();
  if (!sid) return false;
  const sandboxId = selectedId || await currentSandboxIdForSend();
  if (!sandboxId) return false;
  try {
    const body = await apiFetch(chatWorktreesPath(sandboxId), "GET");
    const list = (body && body.data) || [];
    const w = list.find((entry) => entry.session_id === sid);
    if (!w) return false;
    openDiffDrawer({ id: sandboxId }, {
      title: `Diff: ${w.dest} @ ${w.branch || "worktree"}`,
      subtitle: (w.title && String(w.title).trim()) || String(sid).slice(0, 8),
      url: `${chatWorktreesPath(sandboxId)}/${encodeURIComponent(sid)}/diff`,
      patchUrl: `${chatWorktreesPath(sandboxId)}/${encodeURIComponent(sid)}/diff?format=patch`,
      patchName: `${w.dest}-chat-worktree.patch`,
      commitUrl: `${chatWorktreesPath(sandboxId)}/${encodeURIComponent(sid)}/commit`,
      publishUrl: `${chatWorktreesPath(sandboxId)}/${encodeURIComponent(sid)}/publish`,
      resumeUrl: `${chatWorktreesPath(sandboxId)}/${encodeURIComponent(sid)}/publish/resume`,
    });
    return true;
  } catch (_e) {
    return false;
  }
}

/// The chat side panel's header Diff button opens the worktree diff
/// drawer through this hook (the button lives in the panel header now).
window.nagentSandboxesView = { openChatWorktreeDiff };

let persistChain = Promise.resolve();
let pendingPersistCount = 0;
let persistingSid = null;

function persistSessionSandbox(idOrNull) {
  pendingPersistCount += 1;
  const run = async () => {
    const sid = await getServerSessionId();
    if (!sid) return;
    persistingSid = sid;
    try {
      await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`, "PATCH", {
        sandbox: idOrNull || null,
      });
      cachedSessionId = sid;
    } finally {
      if (persistingSid === sid) persistingSid = null;
    }
  };
  const next = persistChain.then(run, run);
  persistChain = next.catch(() => {});
  return next;
}

export async function currentSandboxIdForSend() {
  if (!enabled) return null;
  const sid = await getServerSessionId();
  if (!sid) return null;
  if (pendingPersistCount > 0) {
    try {
      await persistChain;
    } catch (_e) {}
  }
  if (cachedSessionId !== sid) await loadSessionSandbox();
  return selectedId || null;
}

function wirePill() {
  const btn = $("chat-sandbox-btn");
  if (!btn || isWired(btn)) return;
  markWired(btn);
  btn.addEventListener("click", (ev) => {
    ev.stopPropagation();
    const menu = $("chat-sandbox-menu");
    if (!menu) return;
    const open = menu.hidden;
    if (open) renderSandboxMenu();
    menu.hidden = !open;
    btn.setAttribute("aria-expanded", open ? "true" : "false");
  });
  document.addEventListener("click", (ev) => {
    const wrap = $("chat-sandbox-wrap");
    if (wrap && !wrap.contains(ev.target)) closeSandboxMenu();
  });
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") closeSandboxMenu();
  });
  renderPill();
}

function wireCreateForm() {
  const form = $("sandbox-create-form");
  if (!form || isWired(form)) return;
  markWired(form);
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

  document.addEventListener("nagent:worktree-updated", () => {
    if (enabled && cachedSessionId) void syncWorktreeState(cachedSessionId);
  });
}

function applyFeatures(features) {
  enabled = Boolean(features && features.sandboxes);
  mode.setSandboxesEnabled(enabled);
  renderPill();
  if (enabled) {
    refreshSandboxes().catch((err) => setStatus(`Could not load sandboxes: ${err.message}`, true));
    void loadSessionSandbox();
  }
}

function init() {
  enabled = feature("sandboxes");
  mode.setSandboxesEnabled(enabled);
  wire();
  renderPill();
  subscribeFeatures(applyFeatures);
  if (enabled) {
    refreshSandboxes().catch(() => {});
    void loadSessionSandbox();
  }
}

init();
