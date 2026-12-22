// Chat side panel — sandbox worktree explorer (plan 1797927782729).
//
// The panel follows the current chat: when the session has a worktree
// attached the panel shows it; moving to a session without one closes
// the panel ("on le retire"). Switches, worktree tool activity and the
// Sandboxes tab's worktree notifications all drive the same
// `syncToSession`. Files open in a dedicated wide column (`#chat-file`)
// between the tree and the chat; refreshes are event-driven (tool
// writes, round ends) — there is no manual refresh button and no
// polling loop.
import { SandboxExplorer, buildFilePaneHeader, renderFileContent, createFilePane, renderDiffRuler, renderSplitHunks } from "/static/sandbox-explorer.js";
import { getServerSessionId } from "/static/chat/server-sync.js";
import { mode } from "/static/mode.js";

const $ = (id) => document.getElementById(id);
let explorer = null;
let currentTargetKey = "";
let explorerJustCreated = false;
let syncGen = 0;
let lastNotifyKey = "";
let fileColumnPath = null;
let fileColumnSplit = false;

function insertIntoComposer(path) {
  const input = $("chat-input");
  if (input) { input.value = `@file:${path} ` + input.value; input.focus(); }
}

let diffBtn = null;

/// Discreet dev-mode action in the tree header: opens the worktree
/// diff drawer (Sandboxes tab hook). Visible only while the session
/// has a worktree — same gating as the old chat-header button.
function ensureDiffButton() {
  if (diffBtn) return diffBtn;
  diffBtn = document.createElement("button");
  diffBtn.type = "button";
  diffBtn.className = "ghost explorer-diff-btn";
  diffBtn.hidden = true;
  diffBtn.setAttribute("aria-label", "Open the worktree diff");
  diffBtn.innerHTML =
    '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><line x1="6" y1="3" x2="6" y2="15"></line><circle cx="18" cy="6" r="3"></circle><circle cx="6" cy="18" r="3"></circle><path d="M18 9a9 9 0 0 1-9 9"></path></svg><span>Diff</span>';
  diffBtn.addEventListener("click", () => {
    window.nagentSandboxesView?.openChatWorktreeDiff();
  });
  return diffBtn;
}

/// Show/hide the header Diff button and refresh its tooltip from the
/// worktree entry (branch, repo, head, dirty state, path).
function setDiffButton(wt) {
  const btn = ensureDiffButton();
  if (!wt) {
    btn.hidden = true;
    return;
  }
  const parts = [
    wt.branch || "worktree",
    wt.dest && `repo ${wt.dest}`,
    wt.head,
    wt.dirty ? "dirty" : "",
    wt.path,
  ].filter(Boolean);
  btn.title = `Open the worktree diff · ${parts.join(" · ")}`;
  btn.hidden = false;
}

function closeFileColumn() {
  const col = $("chat-file");
  fileColumnPath = null;
  if (!col) return;
  col.dataset.open = "false";
  col.textContent = "";
}

/// Open a file in the dedicated column between the tree and the chat
/// (the chat column is pushed right while it animates open). `silent`
/// keeps what is on screen when a background refresh fails (file
/// deleted mid-session).
async function openFileInColumn(path, opts = {}) {
  const col = $("chat-file");
  if (!col || !explorer) return;
  const diffEntry = explorer.diffMap.get(path);
  let fileData, diffData = null;
  try {
    fileData = await explorer.apiFetch(`/file?path=${encodeURIComponent(path)}`);
    if (diffEntry) {
      try {
        const d = await explorer.apiFetch(`/diff?format=json`);
        diffData = (d.files || []).find((f) => f.path === path);
      } catch (_e) {}
    }
  } catch (err) {
    if (opts.silent && fileColumnPath === path) return;
    col.textContent = "";
    col.appendChild(buildFilePaneHeader(path, diffEntry, closeFileColumn));
    const errPane = createFilePane();
    const p = document.createElement("p");
    p.className = "explorer-error";
    p.textContent = `Could not load: ${err.message}`;
    errPane.body.appendChild(p);
    col.appendChild(errPane.wrap);
    fileColumnPath = path;
    col.dataset.open = "true";
    return;
  }
  col.textContent = "";
  const pane = createFilePane();
  renderFileContent(pane.body, fileData, diffData, path, insertIntoComposer);
  renderDiffRuler(pane.ruler, diffData, fileData.total_lines || 0);
  let splitWrap = null;
  if (diffData) {
    splitWrap = document.createElement("div");
    splitWrap.className = "explorer-splitwrap";
    splitWrap.appendChild(renderSplitHunks(diffData));
  }
  const applyView = (split) => {
    pane.wrap.hidden = split;
    if (splitWrap) splitWrap.hidden = !split;
  };
  applyView(fileColumnSplit && Boolean(splitWrap));
  const header = buildFilePaneHeader(path, diffEntry, closeFileColumn, splitWrap ? (btn) => {
    fileColumnSplit = !fileColumnSplit;
    applyView(fileColumnSplit);
    btn.textContent = fileColumnSplit ? "Unified" : "Split";
  } : null);
  if (splitWrap && fileColumnSplit) {
    const btn = header.querySelector(".explorer-split-btn");
    if (btn) btn.textContent = "Unified";
  }
  col.appendChild(header);
  col.appendChild(pane.wrap);
  if (splitWrap) col.appendChild(splitWrap);
  fileColumnPath = path;
  col.dataset.open = "true";
}

async function apiFetch(path) {
  const resp = await fetch(path, {
    method: "GET", credentials: "same-origin", cache: "no-store",
    headers: { Accept: "application/json", ...window.nagentAuth?.csrfHeaders?.() },
  });
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return resp.json();
}

/// The chat worktree of `sid`, or null when the session has none (or
/// no sandbox). The first repo clone is deliberately not a fallback:
/// the side panel mirrors the chat's worktree, repos live in the
/// Sandboxes tab.
async function resolveWorktreeTarget(sid) {
  if (!sid) return null;
  let session;
  try { session = await apiFetch(`/v1/chat/session/${encodeURIComponent(sid)}`); }
  catch (_e) { return null; }
  const sandboxId = session?.sandbox_id;
  if (!sandboxId) return null;
  try {
    const wts = await apiFetch(`/api/sandboxes/${encodeURIComponent(sandboxId)}/chat-worktrees`);
    const wt = (wts.data || []).find((w) => w.session_id === sid);
    if (wt) {
      return {
        sandboxId,
        wt,
        baseUrl: `/api/sandboxes/${encodeURIComponent(sandboxId)}/chat-worktrees/${encodeURIComponent(sid)}`,
        title: `Worktree · ${wt.dest || sid.slice(0, 8)}`,
      };
    }
  } catch (_e) {}
  return null;
}

function panelIsOpen() {
  const panel = $("chat-explorer");
  return Boolean(panel && panel.dataset.open === "true");
}

function setPanelOpen(open) {
  const panel = $("chat-explorer");
  const btn = $("chat-explorer-btn");
  if (!panel) return;
  panel.dataset.open = open ? "true" : "false";
  if (btn) btn.setAttribute("aria-expanded", open ? "true" : "false");
  if (!open) {
    closeFileColumn();
    return;
  }
  const badge = $("chat-explorer-btn-badge");
  if (badge && explorer) {
    const count = explorer.diffMap.size;
    if (count > 0) { badge.textContent = String(count); badge.hidden = false; }
    else { badge.hidden = true; }
  }
}

function ensureExplorerFor(target) {
  const panel = $("chat-explorer");
  const key = `${target.sandboxId}|${target.baseUrl}`;
  explorerJustCreated = false;
  if (!explorer || currentTargetKey !== key) {
    currentTargetKey = key;
    explorerJustCreated = true;
    // The open file belonged to the previous worktree: drop it.
    closeFileColumn();
    fileColumnSplit = false;
    panel.textContent = "";
    explorer = new SandboxExplorer(panel, {
      baseUrl: target.baseUrl,
      title: target.title,
      headerExtra: ensureDiffButton(),
      onFileOpen: (path) => openFileInColumn(path),
    });
  }
  return explorer;
}

/// Point the panel at the current chat's worktree: show it when one is
/// attached, close it when the session has none. `sid` overrides the
/// live session (the `nagent:session-switch` event carries the id it
/// is switching to, before the chat runtime catches up).
async function syncToSession(sid) {
  const gen = ++syncGen;
  const target = await resolveWorktreeTarget(sid ?? (await getServerSessionId()));
  if (gen !== syncGen) return; // a newer sync superseded this one
  setDiffButton(target ? target.wt : null);
  if (target) {
    const ex = ensureExplorerFor(target);
    if (explorerJustCreated) void ex.load();
    else void ex.autoRefresh();
    if (!panelIsOpen()) setPanelOpen(true);
  } else if (panelIsOpen()) {
    setPanelOpen(false);
  }
}

async function toggleExplorer() {
  if (panelIsOpen()) {
    setPanelOpen(false);
    return;
  }
  const sid = await getServerSessionId();
  const target = await resolveWorktreeTarget(sid);
  setDiffButton(target ? target.wt : null);
  if (!target) {
    const panel = $("chat-explorer");
    panel.textContent = "";
    const p = document.createElement("p");
    p.className = "explorer-error";
    p.style.padding = "1rem";
    p.textContent = "No worktree attached to this chat.";
    panel.appendChild(p);
    setPanelOpen(true);
    return;
  }
  const ex = ensureExplorerFor(target);
  if (explorerJustCreated) void ex.load();
  else void ex.autoRefresh();
  setPanelOpen(true);
}

/// Called by the Sandboxes tab (`refreshWorktreeIcon`): deduped on
/// (session, worktree state) so repeated notifications do not re-sync.
function notifyWorktreeState(state) {
  if (!state) return;
  const key = `${state.sid || ""}|${state.hasWorktree ? "1" : "0"}`;
  if (key === lastNotifyKey) return;
  lastNotifyKey = key;
  void syncToSession(state.sid);
}

// Event-driven refresh: the panel re-pulls on real agent activity
// while the chat view is active — never on a timer. Tool writes are
// debounced so a round with 50 tool calls refreshes once per lull,
// not per call; the round end is the catch-all for anything missed.
const TOOL_REFRESH_DEBOUNCE_MS = 800;
let toolRefreshTimer = null;

function chatViewActive() {
  return mode.current() === "discussion";
}

/// Tree + open file column refresh — event-driven, no polling.
async function refreshAll() {
  if (!explorer) return;
  await explorer.autoRefresh();
  if (fileColumnPath) await openFileInColumn(fileColumnPath, { silent: true });
}

function scheduleToolRefresh() {
  if (!panelIsOpen() || !explorer || !chatViewActive()) return;
  if (toolRefreshTimer) clearTimeout(toolRefreshTimer);
  toolRefreshTimer = setTimeout(() => {
    toolRefreshTimer = null;
    if (panelIsOpen() && explorer) void refreshAll();
  }, TOOL_REFRESH_DEBOUNCE_MS);
}

function onRoundEnd() {
  if (toolRefreshTimer) {
    clearTimeout(toolRefreshTimer);
    toolRefreshTimer = null;
  }
  if (panelIsOpen() && explorer && chatViewActive()) void refreshAll();
}

export function initChatExplorer() {
  const btn = $("chat-explorer-btn");
  if (!btn) return;
  btn.addEventListener("click", toggleExplorer);
  window.nagentChatExplorer = { notifyWorktreeState };
  document.addEventListener("nagent:session-switch", (ev) => {
    void syncToSession(ev.detail && ev.detail.id);
  });
  document.addEventListener("nagent:worktree-updated", () => {
    void syncToSession();
  });
  document.addEventListener("nagent:tool-done", scheduleToolRefresh);
  window.addEventListener("chat-stream-state", (ev) => {
    if (ev.detail && ev.detail.streaming === false) onRoundEnd();
  });
  document.addEventListener("modechange", (ev) => {
    if (ev.detail && ev.detail.mode === "discussion") onRoundEnd();
  });
  import("/static/chat/features.js").then(({ feature }) => {
    if (feature("sandboxes")) btn.hidden = false;
  }).catch(() => {});
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initChatExplorer);
} else {
  initChatExplorer();
}