import { loadHistory, loadSessions } from "/static/chat-sessions.js";
import { ensureHistoryFromServer } from "/static/chat/server-sync.js";
import {
  formatMarkdown,
  formatJson,
  formatHtml,
  downloadBlob,
  filenameFor,
} from "/static/chat-export.js";

export function refreshExportMenuVisibility(sid) {
  const menu = document.getElementById("chat-export-menu");
  if (!menu) return;
  if (!sid) {
    menu.setAttribute("disabled", "");
    return;
  }
  const history = loadHistory(sid);
  if (history.length === 0) {
    menu.setAttribute("disabled", "");
  } else {
    menu.removeAttribute("disabled");
  }
}

export async function runSessionExport(sid, format) {
  if (!sid) return;
  await ensureHistoryFromServer(sid);
  const sessions = loadSessions();
  const session = sessions.find((s) => s.id === sid);
  const history = loadHistory(sid);
  const payload = {
    id: sid,
    title: session?.title || "",
    messages: history,
  };
  let content, mime, ext;
  try {
    if (format === "md") {
      content = formatMarkdown(payload);
      mime = "text/markdown";
      ext = "md";
    } else if (format === "json") {
      content = formatJson(payload);
      mime = "application/json";
      ext = "json";
    } else if (format === "html") {
      content = formatHtml(payload);
      mime = "text/html";
      ext = "html";
    } else {
      console.warn("chat.js: unknown export format", format);
      return;
    }
  } catch (e) {
    console.warn("chat.js: export formatter threw", e);
    return;
  }
  downloadBlob(content, mime, filenameFor(payload.title, ext));
}
