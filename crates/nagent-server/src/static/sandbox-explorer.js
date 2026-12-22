// Sandbox worktree explorer — VS Code-like file tree (plan 1797927782729).
//
// The tree is a real tree, not a browser: directories expand inline
// (lazy-fetch + cache per level), no back navigation anywhere.
//
// Files: the component can still render a file pane inline (the
// Sandboxes tab drawer, wide and viewport-bounded), but when the owner
// passes `onFileOpen` it diverts file clicks to that callback — the
// chat side panel opens a dedicated wide column instead of squeezing
// the code into the 340px tree panel.
//
// There is no manual refresh button and no polling loop: the owner
// calls `autoRefresh()` on real activity — tool writes (`nagent:tool-
// done`), round ends (`chat-stream-state`), worktree changes and chat
// switches — so an idle chat costs nothing.
import { ensureHighlight } from "/static/vendor-lazy.js";

// Monochrome stroke glyphs, same icon language as the chat header
// buttons (currentColor, 2px stroke) — the app has no emoji icon set.
const ICON_DIR =
  '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const ICON_FILE =
  '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M13 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z"/><path d="M13 2v7h7"/></svg>';

export class SandboxExplorer {
  constructor(container, opts) {
    this.container = container;
    this.baseUrl = opts.baseUrl;
    this.title = opts.title || "Files";
    this.onOpenInChat = opts.onOpenInChat || null;
    this.onFileOpen = opts.onFileOpen || null;
    this.headerExtra = opts.headerExtra || null;
    this.expandedDirs = new Set();
    this.childrenCache = new Map();
    this.diffMap = new Map();
    this.rollup = new Map();
    this.statusMap = new Map();
    this.selectedFile = null;
    this.currentView = "tree";
    this.csrfHeaders = window.nagentAuth?.csrfHeaders?.() || {};
    this.treeView = null;
    this.fileView = null;
    this.refreshing = false;
  }

  async apiFetch(path) {
    const resp = await fetch(`${this.baseUrl}${path}`, {
      method: "GET", credentials: "same-origin", cache: "no-store",
      headers: { Accept: "application/json", ...this.csrfHeaders },
    });
    const text = await resp.text();
    let parsed = null;
    try { parsed = text ? JSON.parse(text) : null; } catch (_e) { parsed = null; }
    if (!resp.ok) {
      const err = new Error((parsed && (parsed.error || parsed.message)) || `HTTP ${resp.status}`);
      err.status = resp.status;
      throw err;
    }
    return parsed;
  }

  async load() {
    this.container.textContent = "";
    this.container.classList.add("sandbox-explorer");
    this.buildShell();
    await Promise.allSettled([this.loadNumstat(), this.loadStatus()]);
    this.renderStats();
    await this.loadLevel("");
  }

  buildShell() {
    this.treeView = document.createElement("div");
    this.treeView.className = "explorer-treeview";

    const header = document.createElement("div");
    header.className = "explorer-header";
    const title = document.createElement("span");
    title.className = "explorer-header-title";
    title.textContent = this.title;
    title.title = this.title;
    header.appendChild(title);
    // Owner-supplied header action (e.g. the chat panel's Diff button);
    // the same node is re-appended whenever the shell is rebuilt.
    if (this.headerExtra) header.appendChild(this.headerExtra);
    this.treeView.appendChild(header);

    this.statsEl = document.createElement("div");
    this.statsEl.className = "explorer-stats";
    this.treeView.appendChild(this.statsEl);

    this.treeEl = document.createElement("div");
    this.treeEl.className = "explorer-tree";
    this.treeView.appendChild(this.treeEl);

    // Inline file pane: only used when no onFileOpen diversion is set
    // (the Sandboxes tab drawer); the chat panel diverts to a column.
    this.fileView = document.createElement("div");
    this.fileView.className = "explorer-fileview";
    this.fileView.hidden = true;

    this.container.appendChild(this.treeView);
    this.container.appendChild(this.fileView);
  }

  renderStats() {
    const stats = this.statsEl;
    stats.textContent = "";
    stats.classList.remove("explorer-stats-clean");
    let totalAdded = 0, totalDeleted = 0, fileCount = 0;
    for (const [, v] of this.diffMap) { totalAdded += v.added; totalDeleted += v.deleted; fileCount++; }
    if (fileCount > 0) {
      const countSpan = document.createElement("span");
      countSpan.className = "explorer-stats-count";
      countSpan.textContent = `${fileCount} file${fileCount === 1 ? "" : "s"}`;
      const addSpan = document.createElement("span");
      addSpan.className = "diff-add";
      addSpan.textContent = `+${totalAdded}`;
      const delSpan = document.createElement("span");
      delSpan.className = "diff-del";
      delSpan.textContent = `−${totalDeleted}`;
      stats.append(countSpan, addSpan, delSpan);
    } else {
      stats.textContent = "No changes";
      stats.classList.add("explorer-stats-clean");
    }
  }

  async loadNumstat() {
    try {
      const d = await this.apiFetch("/numstat");
      this.diffMap.clear();
      for (const f of d.files || []) {
        this.diffMap.set(f.path, { added: f.added, deleted: f.deleted, status: f.status });
      }
    } catch (_e) {}
    this.buildRollup();
  }

  /// Aggregate the per-file diff counts onto every parent directory so
  /// the tree shows where the changes live (VS Code folder badges) —
  /// finding a modified file from the tree without expanding everything.
  buildRollup() {
    this.rollup.clear();
    for (const [path, v] of this.diffMap) {
      const parts = path.split("/");
      for (let i = 1; i < parts.length; i++) {
        const dir = parts.slice(0, i).join("/");
        const cur = this.rollup.get(dir) || { added: 0, deleted: 0 };
        cur.added += v.added;
        cur.deleted += v.deleted;
        this.rollup.set(dir, cur);
      }
    }
  }

  async loadStatus() {
    try {
      const d = await this.apiFetch("/status");
      this.statusMap.clear();
      for (const e of d.data || []) { this.statusMap.set(e.path, e.status); }
    } catch (_e) {}
  }

  showTreeView() {
    this.currentView = "tree";
    this.selectedFile = null;
    if (this.fileView) {
      this.fileView.hidden = true;
      this.treeView.hidden = false;
    }
  }

  /// Fetch one tree level (cached) and return its entries.
  async fetchLevel(relPath) {
    if (this.childrenCache.has(relPath)) return this.childrenCache.get(relPath);
    const q = relPath ? `?path=${encodeURIComponent(relPath)}` : "";
    const result = await this.apiFetch(`/tree${q}`);
    this.childrenCache.set(relPath, result);
    return result;
  }

  /// Rebuild the tree view from the caches. Expanded directories are
  /// re-fetched and re-rendered recursively so the rebuild is fully
  /// awaited (deterministic scroll restore).
  async loadLevel(relPath) {
    this.treeEl.textContent = "";
    let result;
    try {
      result = await this.fetchLevel(relPath);
    } catch (err) {
      const p = document.createElement("p");
      p.className = "explorer-error";
      p.textContent = `Could not load: ${err.message}`;
      this.treeEl.appendChild(p);
      return;
    }
    for (const entry of result.entries || []) {
      const wrap = this.buildNode(entry, 0);
      this.treeEl.appendChild(wrap);
      if (entry.kind === "dir" && this.expandedDirs.has(entry.path)) {
        wrap.querySelector(".explorer-children").hidden = false;
        await this.renderChildren(entry, wrap.querySelector(".explorer-children"), 0);
      }
    }
    if (result.truncated) {
      const p = document.createElement("p");
      p.className = "explorer-truncated";
      p.textContent = "Listing truncated at cap.";
      this.treeEl.appendChild(p);
    }
  }

  buildNode(entry, depth) {
    const wrap = document.createElement("div");
    wrap.className = "explorer-node-wrap";

    const node = document.createElement("div");
    node.className = "explorer-node";
    node.dataset.path = entry.path;
    node.dataset.kind = entry.kind;
    node.style.setProperty("--depth", depth);

    const twist = document.createElement("span");
    twist.className = "explorer-twist";
    if (entry.kind === "dir") twist.textContent = this.expandedDirs.has(entry.path) ? "▾" : "▸";
    node.appendChild(twist);

    const icon = document.createElement("span");
    icon.className = "explorer-icon";
    icon.innerHTML = entry.kind === "dir" ? ICON_DIR : ICON_FILE;
    node.appendChild(icon);

    const name = document.createElement("span");
    name.className = "explorer-name";
    name.textContent = entry.name;
    node.appendChild(name);

    // Directories carry the aggregated counts of everything below
    // them; files carry their own diff numbers.
    const diff = entry.kind === "dir"
      ? this.rollup.get(entry.path)
      : this.diffMap.get(entry.path);
    if (diff) {
      const badges = document.createElement("span");
      badges.className = "explorer-badges";
      if (diff.added > 0) {
        const a = document.createElement("span");
        a.className = "diff-add";
        a.textContent = `+${diff.added}`;
        badges.appendChild(a);
      }
      if (diff.deleted > 0) {
        const d = document.createElement("span");
        d.className = "diff-del";
        d.textContent = `−${diff.deleted}`;
        badges.appendChild(d);
      }
      node.appendChild(badges);
    }

    const gs = this.statusMap.get(entry.path);
    if (gs) {
      const badge = document.createElement("span");
      badge.className = "explorer-git-badge";
      const x = gs[0], y = gs[1];
      if (gs === "??") { badge.textContent = "U"; badge.classList.add("git-untracked"); badge.title = "Untracked"; }
      else if (x !== " " && x !== "?") { badge.textContent = x; badge.classList.add("git-staged"); badge.title = `Staged: ${x}`; }
      else if (y !== " ") { badge.textContent = y; badge.classList.add("git-unstaged"); badge.title = `Unstaged: ${y}`; }
      if (badge.textContent) node.appendChild(badge);
    }

    wrap.appendChild(node);

    if (entry.kind === "dir") {
      const children = document.createElement("div");
      children.className = "explorer-children";
      children.hidden = true;
      wrap.appendChild(children);
      node.addEventListener("click", () => this.toggleDir(entry, depth, twist, children));
    } else {
      node.addEventListener("click", () => {
        if (this.onFileOpen) this.onFileOpen(entry.path);
        else this.openFileInline(entry.path);
      });
    }
    return wrap;
  }

  async toggleDir(entry, depth, twist, children) {
    if (this.expandedDirs.has(entry.path)) {
      this.expandedDirs.delete(entry.path);
      twist.textContent = "▸";
      children.hidden = true;
      return;
    }
    this.expandedDirs.add(entry.path);
    twist.textContent = "▾";
    children.hidden = false;
    await this.renderChildren(entry, children, depth);
  }

  /// Fill the children container of an expanded dir (recursively for
  /// nested expanded dirs).
  async renderChildren(entry, children, depth) {
    children.textContent = "";
    let result;
    try {
      result = await this.fetchLevel(entry.path);
    } catch (err) {
      const p = document.createElement("p");
      p.className = "explorer-error";
      p.textContent = `Could not load: ${err.message}`;
      children.appendChild(p);
      return;
    }
    for (const child of result.entries || []) {
      const wrap = this.buildNode(child, depth + 1);
      children.appendChild(wrap);
      if (child.kind === "dir" && this.expandedDirs.has(child.path)) {
        const sub = wrap.querySelector(".explorer-children");
        sub.hidden = false;
        await this.renderChildren(child, sub, depth + 1);
      }
    }
    if (result.truncated) {
      const p = document.createElement("p");
      p.className = "explorer-truncated";
      p.textContent = "Listing truncated at cap.";
      children.appendChild(p);
    }
  }

  /// Live refresh of the tree: re-pull badges/status and the open
  /// listings while the view stays as it is (expanded dirs, scroll
  /// position). Event-driven: the owner calls this on tool writes,
  /// round ends and chat switches — there is no polling loop.
  async autoRefresh() {
    if (this.refreshing) return;
    this.refreshing = true;
    try {
      await Promise.allSettled([this.loadNumstat(), this.loadStatus()]);
      this.renderStats();
      const scroll = this.treeEl.scrollTop;
      this.childrenCache.clear();
      await this.loadLevel("");
      this.treeEl.scrollTop = scroll;
    } finally {
      this.refreshing = false;
    }
  }

/// Inline file pane (Sandboxes tab drawer only — wide and
/// viewport-bounded, so the code scrolls properly).
  async openFileInline(path, opts = {}) {
    this.selectedFile = path;
    this.currentView = "file";
    this.fileView.hidden = false;
    this.treeView.hidden = true;
    this.fileView.textContent = "";

    const header = buildFilePaneHeader(path, this.diffMap.get(path), () => {
      this.showTreeView();
    });
    this.fileView.appendChild(header);

    const pane = createFilePane();
    const loading = document.createElement("p");
    loading.className = "explorer-loading";
    loading.textContent = "Loading…";
    pane.body.appendChild(loading);
    this.fileView.appendChild(pane.wrap);

    let fileData, diffData = null;
    try {
      fileData = await this.apiFetch(`/file?path=${encodeURIComponent(path)}`);
      if (this.diffMap.get(path)) {
        try {
          const d = await this.apiFetch(`/diff?format=json`);
          diffData = (d.files || []).find((f) => f.path === path);
        } catch (_e) {}
      }
    } catch (err) {
      // Silent refresh of a file that vanished (deleted in the
      // worktree): fall back to the tree instead of an error page.
      if (opts.silent) {
        this.showTreeView();
        return;
      }
      pane.body.textContent = "";
      const p = document.createElement("p");
      p.className = "explorer-error";
      p.textContent = `Could not load: ${err.message}`;
      pane.body.appendChild(p);
      return;
    }

    pane.body.textContent = "";
    renderFileContent(pane.body, fileData, diffData, path, this.onOpenInChat);
    renderDiffRuler(pane.ruler, diffData, fileData.total_lines || 0);
  }
}

/// File pane shell: body scrollport + right-edge diff overview ruler
/// (VS Code overview-ruler style — colored blocks proportional to the
/// file's line numbers). The header is built separately with
/// `buildFilePaneHeader`.
export function createFilePane() {
  const wrap = document.createElement("div");
  wrap.className = "explorer-filewrap";
  const body = document.createElement("div");
  body.className = "explorer-file-body";
  const ruler = document.createElement("div");
  ruler.className = "explorer-file-ruler";
  wrap.appendChild(body);
  wrap.appendChild(ruler);
  return { wrap, body, ruler };
}

/// Paint the overview ruler: one block per contiguous diff range,
/// positioned proportionally over the file's total line count. Green
/// for insertions, red for the positions where content was deleted.
export function renderDiffRuler(el, diffData, totalLines) {
  el.textContent = "";
  if (!diffData || !totalLines || !Array.isArray(diffData.hunks)) return;
  const ranges = [];
  for (const hunk of diffData.hunks) {
    const m = hunk.header.match(/^@@\s*(-\d+(?:,\d+)?)\s*\+(\d+(?:,\d+)?)\s*@@/);
    if (!m) continue;
    let newLine = parseInt(m[2], 10);
    let runKind = null;
    let runStart = 0;
    let runEnd = 0;
    const flushRun = () => {
      if (runKind) ranges.push({ start: runStart, end: runEnd, kind: runKind });
      runKind = null;
    };
    for (const line of hunk.lines || []) {
      if (line.prefix === "+") {
        if (runKind !== "added") {
          flushRun();
          runKind = "added";
          runStart = newLine;
          runEnd = newLine;
        } else {
          runEnd = newLine;
        }
        newLine++;
      } else if (line.prefix === "-") {
        if (runKind !== "deleted") {
          flushRun();
          runKind = "deleted";
          runStart = newLine;
          runEnd = newLine;
        } else {
          runEnd = newLine;
        }
      } else {
        flushRun();
        newLine++;
      }
    }
    flushRun();
  }
  for (const r of ranges) {
    const span = document.createElement("span");
    span.className = r.kind === "added" ? "ruler-added" : "ruler-deleted";
    const top = ((r.start - 1) / totalLines) * 100;
    if (r.kind === "added") {
      span.style.top = `${top}%`;
      span.style.height = `${Math.max(((r.end - r.start + 1) / totalLines) * 100, 0.8)}%`;
    } else {
      // Deletion positions coincide with the insertion block that
      // replaced them: park the red tick just above so the green block
      // (appended later) does not paint over it.
      span.style.top = `${Math.max(top - 1.2, 0)}%`;
      span.style.height = "0.9%";
    }
    el.appendChild(span);
  }
}

/// File pane header: close button, path title, diff badges, optional
/// view-mode toggle (inline ↔ side-by-side) supplied by the owner.
export function buildFilePaneHeader(path, diffEntry, onClose, onToggleView) {
  const header = document.createElement("div");
  header.className = "explorer-header explorer-file-header";
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "ghost explorer-file-close-btn";
  closeBtn.textContent = "×";
  closeBtn.title = "Close file";
  closeBtn.addEventListener("click", onClose);
  header.appendChild(closeBtn);
  const title = document.createElement("span");
  title.className = "explorer-header-title";
  title.textContent = path;
  title.title = path;
  header.appendChild(title);
  if (diffEntry) {
    const badges = document.createElement("span");
    badges.className = "explorer-badges";
    if (diffEntry.added > 0) { const a = document.createElement("span"); a.className = "diff-add"; a.textContent = `+${diffEntry.added}`; badges.appendChild(a); }
    if (diffEntry.deleted > 0) { const d = document.createElement("span"); d.className = "diff-del"; d.textContent = `−${diffEntry.deleted}`; badges.appendChild(d); }
    header.appendChild(badges);
  }
  if (onToggleView) {
    const toggleBtn = document.createElement("button");
    toggleBtn.type = "button";
    toggleBtn.className = "ghost explorer-split-btn";
    toggleBtn.textContent = "Split";
    toggleBtn.title = "Toggle inline / side-by-side diff view";
    toggleBtn.addEventListener("click", () => onToggleView(toggleBtn));
    header.appendChild(toggleBtn);
  }
  return header;
}

/// Align one hunk's lines into side-by-side rows: context lines appear
/// in both columns, a deletion only on the left, an addition only on
/// the right; a deletion followed by an addition becomes one "change"
/// row (old text left, new text right).
export function buildSplitRows(hunk) {
  const rows = [];
  let pendingDels = [];
  for (const l of hunk.lines || []) {
    if (l.prefix === "-") {
      pendingDels.push(l.text);
    } else if (l.prefix === "+") {
      if (pendingDels.length > 0) {
        rows.push({ left: pendingDels.shift(), right: l.text, kind: "change" });
      } else {
        rows.push({ left: null, right: l.text, kind: "add" });
      }
    } else {
      while (pendingDels.length > 0) {
        rows.push({ left: pendingDels.shift(), right: null, kind: "del" });
      }
      rows.push({ left: l.text, right: l.text, kind: "ctx" });
    }
  }
  while (pendingDels.length > 0) {
    rows.push({ left: pendingDels.shift(), right: null, kind: "del" });
  }
  return rows;
}

/// Side-by-side rendering of one diff file's hunks (old left, new
/// right). Shared by the diff drawer and the chat file column.
export function renderSplitHunks(file) {
  const container = document.createElement("div");
  container.className = "sandbox-diff-split";
  for (const h of file.hunks || []) {
    const hHeader = document.createElement("div");
    hHeader.className = "sandbox-diff-hunk-header";
    hHeader.textContent = h.header;
    container.appendChild(hHeader);
    const table = document.createElement("div");
    table.className = "sandbox-diff-split-table";
    for (const row of buildSplitRows(h)) {
      const rowEl = document.createElement("div");
      rowEl.className = "sandbox-diff-split-row";
      const left = document.createElement("span");
      left.className = "sandbox-diff-split-cell sandbox-diff-split-left";
      if (row.left !== null) {
        left.textContent = row.left;
        if (row.kind === "del" || row.kind === "change") left.classList.add("diff-del-bg");
      } else {
        left.classList.add("sandbox-diff-split-empty");
      }
      const right = document.createElement("span");
      right.className = "sandbox-diff-split-cell sandbox-diff-split-right";
      if (row.right !== null) {
        right.textContent = row.right;
        if (row.kind === "add" || row.kind === "change") right.classList.add("diff-add-bg");
      } else {
        right.classList.add("sandbox-diff-split-empty");
      }
      rowEl.append(left, right);
      table.appendChild(rowEl);
    }
    container.appendChild(table);
  }
  return container;
}

/// Render the code body of a file pane into `body` (line gutter,
/// numbers, diff marks, actions, syntax highlighting). Removed lines
/// are rendered as their own red rows (old-file number, `−` gutter)
/// inserted at the position where the new file no longer has them, so
/// a replacement shows both sides instead of a bare gutter tick.
export function renderFileContent(body, fileData, diffData, path, onOpenInChat) {
  const lineDiff = new Map();
  const deletedBefore = new Map();
  if (diffData) {
    for (const hunk of diffData.hunks || []) {
      // The server formats hunk headers as "@@-a,b +c,d @@ …" (no
      // space after the opening @@), unlike unified diff output.
      const m = hunk.header.match(/^@@\s*(-\d+(?:,\d+)?)\s*\+(\d+(?:,\d+)?)\s*@@/);
      if (!m) continue;
      let newLine = parseInt(m[2], 10);
      let oldLine = parseInt(m[1].slice(1), 10);
      for (const line of hunk.lines || []) {
        if (line.prefix === "+") {
          lineDiff.set(newLine, "+");
          newLine++;
        } else if (line.prefix === "-") {
          const key = newLine;
          const list = deletedBefore.get(key) || [];
          list.push({ text: line.text, old: oldLine });
          deletedBefore.set(key, list);
          oldLine++;
        } else {
          newLine++;
          oldLine++;
        }
      }
    }
  }

  const lines = fileData.content.split("\n");
  const pre = document.createElement("pre");
  pre.className = "explorer-file-content";

  const ext = path.split(".").pop()?.toLowerCase() || "";
  const langMap = { rs: "rust", js: "javascript", ts: "typescript", py: "python", go: "go", json: "json", toml: "toml", md: "markdown", html: "xml", css: "css", yml: "yaml", yaml: "yaml", sh: "bash" };
  const lang = langMap[ext];

  const buildDeletedRow = (del) => {
    const div = document.createElement("div");
    div.className = "explorer-file-line diff-del";
    const gutter = document.createElement("span");
    gutter.className = "explorer-line-gutter";
    gutter.textContent = "−";
    div.appendChild(gutter);
    const num = document.createElement("span");
    num.className = "explorer-line-num";
    num.textContent = String(del.old);
    div.appendChild(num);
    const content = document.createElement("span");
    content.className = "explorer-line-content";
    if (lang) content.classList.add(`language-${lang}`);
    content.textContent = del.text;
    div.appendChild(content);
    return div;
  };

  lines.forEach((text, i) => {
    const lineNum = i + 1;
    for (const del of deletedBefore.get(lineNum) || []) {
      pre.appendChild(buildDeletedRow(del));
    }
    const div = document.createElement("div");
    div.className = "explorer-file-line";
    if (lineDiff.get(lineNum) === "+") div.classList.add("diff-add", "bar-added");

    const gutter = document.createElement("span");
    gutter.className = "explorer-line-gutter";
    if (lineDiff.get(lineNum) === "+") gutter.textContent = "+";
    div.appendChild(gutter);

    const num = document.createElement("span");
    num.className = "explorer-line-num";
    num.textContent = String(lineNum);
    div.appendChild(num);

    const content = document.createElement("span");
    content.className = "explorer-line-content";
    if (lang) content.classList.add(`language-${lang}`);
    content.textContent = text;
    div.appendChild(content);
    pre.appendChild(div);
  });
  for (const del of deletedBefore.get(lines.length + 1) || []) {
    pre.appendChild(buildDeletedRow(del));
  }
  body.appendChild(pre);

  if (fileData.truncated) {
    const p = document.createElement("p");
    p.className = "explorer-truncated";
    p.textContent = `Truncated at ${fileData.total_lines || "?"} lines.`;
    body.appendChild(p);
  }

  const actions = document.createElement("div");
  actions.className = "explorer-file-actions";
  if (onOpenInChat) {
    const chatBtn = document.createElement("button");
    chatBtn.type = "button";
    chatBtn.className = "ghost";
    chatBtn.textContent = "Open in chat";
    chatBtn.addEventListener("click", () => onOpenInChat(path));
    actions.appendChild(chatBtn);
  }
  const copyBtn = document.createElement("button");
  copyBtn.type = "button";
  copyBtn.className = "ghost";
  copyBtn.textContent = "Copy path";
  copyBtn.addEventListener("click", () => {
    navigator.clipboard.writeText(path).then(() => {
      copyBtn.textContent = "Copied!";
      setTimeout(() => { copyBtn.textContent = "Copy path"; }, 1500);
    });
  });
  actions.appendChild(copyBtn);
  body.appendChild(actions);

  if (lang) {
    ensureHighlight(() => {
      if (window.hljs) {
        pre.querySelectorAll(".explorer-line-content").forEach((el) => { window.hljs.highlightElement(el); });
      }
    });
  }
}