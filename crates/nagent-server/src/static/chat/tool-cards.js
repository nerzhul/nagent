import { safeStr, safeNum, formatToolDuration } from "/static/chat/text.js";

export function stripWorktreePrefix(path) {
  const m = String(path).match(/(?:^|\/)worktrees\/[^/]+\/(.+)$/);
  return m ? m[1] : String(path);
}

export function parseToolRich(name, result) {
  if (name !== "local_edit_file" && name !== "local_exec") return null;
  let parsed;
  try {
    parsed = JSON.parse(String(result ?? ""));
  } catch (_e) {
    return null;
  }
  const data = parsed && parsed.data;
  if (!data || typeof data !== "object") return null;
  return { kind: name === "local_edit_file" ? "edit" : "exec", data };
}

const EDIT_DIFF_LINE_CAP = 160;
const EDIT_DIFF_SIDE_LINE_CAP = 6;

function appendEditDiffLines(pre, text, modifier, prefix) {
  if (!text) return;
  const lines = text.split("\n");
  const shown = lines.slice(0, EDIT_DIFF_SIDE_LINE_CAP);
  for (const line of shown) {
    const span = document.createElement("span");
    span.className = `chat-edit-card__line chat-edit-card__line--${modifier}`;
    const clipped = line.length > EDIT_DIFF_LINE_CAP
      ? `${line.slice(0, EDIT_DIFF_LINE_CAP)}…`
      : line;
    span.textContent = `${prefix}${clipped}`;
    pre.appendChild(span);
  }
  if (lines.length > shown.length) {
    const more = document.createElement("span");
    more.className = "chat-edit-card__line chat-edit-card__line--more";
    more.textContent = `… ${lines.length - shown.length} more line(s)`;
    pre.appendChild(more);
  }
}

export function buildEditCard(args, data) {
  const rawPath = safeStr(data?.path) || safeStr(args?.path);
  if (!rawPath) return null;
  const path = stripWorktreePrefix(rawPath);
  const card = document.createElement("div");
  card.className = "chat-edit-card";

  const head = document.createElement("div");
  head.className = "chat-edit-card__head";
  const slash = path.lastIndexOf("/");
  const fileEl = document.createElement("span");
  fileEl.className = "chat-edit-card__file";
  fileEl.textContent = slash >= 0 ? path.slice(slash + 1) : path;
  fileEl.title = rawPath;
  head.appendChild(fileEl);
  if (slash > 0) {
    const dirEl = document.createElement("span");
    dirEl.className = "chat-edit-card__dir";
    dirEl.textContent = path.slice(0, slash);
    head.appendChild(dirEl);
  }
  card.appendChild(head);

  const meta = document.createElement("div");
  meta.className = "chat-edit-card__meta";
  const replacements = safeNum(data?.replacements, 0);
  const countEl = document.createElement("span");
  countEl.textContent = replacements === 1
    ? "1 replacement"
    : `${replacements} replacements`;
  meta.appendChild(countEl);
  if (data?.replace_all === true || args?.replace_all === true) {
    const allEl = document.createElement("span");
    allEl.textContent = "all occurrences";
    meta.appendChild(allEl);
  }
  const before = safeNum(data?.size_before, -1);
  const after = safeNum(data?.size_after, -1);
  if (before >= 0 && after >= 0) {
    const sizeEl = document.createElement("span");
    sizeEl.textContent = `${before} B → ${after} B`;
    meta.appendChild(sizeEl);
    const delta = after - before;
    if (delta !== 0) {
      const deltaEl = document.createElement("span");
      deltaEl.className = delta > 0 ? "diff-add" : "diff-del";
      deltaEl.textContent = `${delta > 0 ? "+" : ""}${delta} B`;
      meta.appendChild(deltaEl);
    }
  }
  card.appendChild(meta);

  const oldText = safeStr(args?.old_string);
  const newText = safeStr(args?.new_string);
  if (oldText || newText) {
    const diff = document.createElement("pre");
    diff.className = "chat-edit-card__diff";
    appendEditDiffLines(diff, oldText, "del", "-");
    appendEditDiffLines(diff, newText, "add", "+");
    card.appendChild(diff);
  }
  return card;
}

const EXEC_COMMAND_CAP = 240;
const EXEC_OUTPUT_LINE_CAP = 20;
const EXEC_OUTPUT_CHAR_CAP = 4000;

function capExecOutput(text) {
  const lines = text.split("\n");
  let shown = lines.slice(0, EXEC_OUTPUT_LINE_CAP).join("\n");
  if (shown.length > EXEC_OUTPUT_CHAR_CAP) {
    shown = shown.slice(0, EXEC_OUTPUT_CHAR_CAP);
  }
  return { shown, truncated: shown.length < text.length };
}

export function buildExecCard(data) {
  if (!data || typeof data !== "object") return null;
  const card = document.createElement("div");
  card.className = "chat-exec-card";

  const command = safeStr(data.command);
  if (command) {
    const cmdEl = document.createElement("div");
    cmdEl.className = "chat-exec-card__command";
    cmdEl.textContent = command.length > EXEC_COMMAND_CAP
      ? `$ ${command.slice(0, EXEC_COMMAND_CAP)}…`
      : `$ ${command}`;
    cmdEl.title = command;
    card.appendChild(cmdEl);
  }

  const meta = document.createElement("div");
  meta.className = "chat-exec-card__meta";
  let metaCount = 0;
  if (data.timed_out === true) {
    const statusEl = document.createElement("span");
    statusEl.className = "diff-del";
    statusEl.textContent = "timed out";
    meta.appendChild(statusEl);
    metaCount += 1;
  } else if (typeof data.exit_code === "number") {
    const statusEl = document.createElement("span");
    statusEl.className = data.exit_code === 0 ? "diff-add" : "diff-del";
    statusEl.textContent = `exit ${data.exit_code}`;
    meta.appendChild(statusEl);
    metaCount += 1;
  }
  const duration = formatToolDuration(data.duration_ms);
  if (duration) {
    const durationEl = document.createElement("span");
    durationEl.textContent = duration;
    meta.appendChild(durationEl);
    metaCount += 1;
  }
  const root = safeStr(data.root);
  const cwd = safeStr(data.cwd);
  if (root && cwd && (cwd === root || cwd.startsWith(`${root}/`))) {
    const cwdEl = document.createElement("span");
    cwdEl.className = "chat-exec-card__cwd";
    cwdEl.textContent = cwd === root ? "." : cwd.slice(root.length + 1);
    cwdEl.title = cwd;
    meta.appendChild(cwdEl);
    metaCount += 1;
  }
  if (metaCount > 0) card.appendChild(meta);

  const stdout = safeStr(data.stdout);
  const stderr = safeStr(data.stderr);
  if (!stdout && !stderr) {
    const emptyEl = document.createElement("span");
    emptyEl.className = "chat-exec-card__empty";
    emptyEl.textContent = "(no output)";
    card.appendChild(emptyEl);
    return card;
  }
  const streams = [[stdout, ""], [stderr, " chat-exec-card__output--stderr"]];
  for (const [text, modifier] of streams) {
    if (!text) continue;
    const capped = capExecOutput(text);
    const pre = document.createElement("pre");
    pre.className = `chat-exec-card__output${modifier}`;
    pre.textContent = capped.shown;
    card.appendChild(pre);
    if (capped.truncated) {
      const moreEl = document.createElement("div");
      moreEl.className = "chat-exec-card__more";
      moreEl.textContent = "… preview truncated — full output in the tool card";
      card.appendChild(moreEl);
    }
  }
  return card;
}
