import { getServerSessionId, refreshServerSessionId } from "/static/chat.js";
import { useApi, showToast } from "/static/vue-support.js";

const api = useApi();

const DOCUMENTS_PATH = "/v1/documents";
const CHAT_SESSION_HEADER = "x-chat-session-id";

export const MAX_FILE_BYTES = 20 * 1024 * 1024;
export const ACCEPTED_EXTENSIONS = ["txt", "pdf", "md", "log"];

function readNagentConfig() {
  if (typeof window !== "undefined") {
    const live = window.__nagentFeatures;
    if (live && typeof live === "object") {
      return { documentsEnabled: Boolean(live.documents) };
    }
  }

  if (typeof document !== "undefined") {
    const el = document.getElementById("nagent-config");
    if (el) {
      try {
        const parsed = JSON.parse(el.textContent || "{}");
        if (parsed && typeof parsed === "object") return parsed;
      } catch (e) {
      }
    }
  }
  return { documentsEnabled: false };
}

export function initDocumentsPanel() {
  const panel = document.getElementById("documents-panel");
  if (!panel) {
    return;
  }

  const trigger = document.getElementById("chat-docs-btn");
  if (!isDocumentsEnabled()) {
    trigger?.setAttribute("hidden", "");
    window.__nagentDrawers?.close("docs", { restoreFocus: false });
    return;
  }
  trigger?.removeAttribute("hidden");
  wireDocumentsPanelEvents();
}

let _panelWired = false;
function wireDocumentsPanelEvents() {
  if (_panelWired) return;
  const panel = document.getElementById("documents-panel");
  const input = document.getElementById("documents-upload-input");
  const btn = document.getElementById("documents-upload-btn");
  if (!panel || !input || !btn) return;
  _panelWired = true;
  btn.addEventListener("click", () => input.click());
  input.addEventListener("change", () => {
    const files = Array.from(input.files || []);
    files.forEach((f) => uploadFile(f));
    input.value = "";
  });

  panel.addEventListener("dragover", (e) => {
    e.preventDefault();
    panel.classList.add("is-dragover");
  });
  panel.addEventListener("dragleave", () => {
    panel.classList.remove("is-dragover");
  });
  panel.addEventListener("drop", (e) => {
    e.preventDefault();
    panel.classList.remove("is-dragover");
    const files = Array.from(e.dataTransfer?.files || []);
    files.forEach((f) => uploadFile(f));
  });

  window.addEventListener("paste", (e) => {
    const target = e.target;
    if (target && (target.tagName === "TEXTAREA" || target.tagName === "INPUT")) {
      return;
    }
    const items = Array.from(e.clipboardData?.files || []);
    if (items.length === 0) return;
    items.forEach((f) => uploadFile(f));
  });
}

function isDocumentsEnabled() {
  if (typeof window === "undefined") return false;

  if (typeof window.__nagentFeature === "function") {
    return Boolean(window.__nagentFeature("documents"));
  }
  const live = window.__nagentFeatures;
  if (live && typeof live === "object") {
    return Boolean(live.documents);
  }

  const cfg = readNagentConfig();
  return cfg ? cfg.documentsEnabled !== false : false;
}

window.addEventListener("app-shell-mounted", () => {
  initDocumentsPanel();
});

if (!window.__nagentDocumentsDeleteWired) {
  window.__nagentDocumentsDeleteWired = true;
  document.addEventListener("nagent:documents-delete", async (e) => {
    const { id, name } = e.detail || {};
    if (!id) return;
    if (!(await window.nagentConfirm(`Delete “${name || "document"}”?`))) return;
    deleteDoc(id);
  });
}
if (typeof window !== "undefined" && window.__nagentSubscribeFeatures) {
  window.__nagentSubscribeFeatures((features) => {
    initDocumentsPanel();
  });
}

export function setSessionId(_id) {
  refresh();
}

export async function refresh() {
  if (!isDocumentsEnabled()) return;
  const panel = document.getElementById("documents-panel");
  if (!panel) return;
  const sid = await getServerSessionId();
  if (!sid) {
    renderEmpty("Waiting for chat session binding…");
    return;
  }
  try {
    const body = await api.get(DOCUMENTS_PATH, { headers: { [CHAT_SESSION_HEADER]: sid } });
    const docs = Array.isArray(body?.data) ? body.data : [];
    renderList(docs);
  } catch (e) {
    if (e.status === 403 || e.status === 503) {
      await refreshServerSessionId();
      return refresh();
    }
    console.warn("documents list failed:", e);
    renderEmpty("List failed (network error).");
  }
}

async function uploadFile(file) {
  if (!isDocumentsEnabled()) {
    showToast("Documents feature is disabled on this server.", "error");
    return;
  }
  const ext = (file.name.split(".").pop() || "").toLowerCase();
  if (!ACCEPTED_EXTENSIONS.includes(ext)) {
    showToast(`Unsupported file type: .${ext}`, "error");
    return;
  }
  if (file.size > MAX_FILE_BYTES) {
    showToast(`File too large (max ${Math.round(MAX_FILE_BYTES / 1024 / 1024)} MB).`, "error");
    return;
  }
  try {
    const created = await uploadFileInBackground(file);
    prependRow(created);
    showToast(`Uploaded ${file.name}.`, "info");
  } catch (e) {
    showToast(`Upload failed: ${e.message}`, "error");
  }
}

export async function uploadFileInBackground(file, { sessionId } = {}) {
  const sid = sessionId ?? (await getServerSessionId());
  if (!sid) throw new Error("No chat session bound");
  const form = new FormData();
  form.append("file", file, file.name);

  const doFetch = () => api.post(DOCUMENTS_PATH, form, { headers: { [CHAT_SESSION_HEADER]: sid } });
  try {
    return await doFetch();
  } catch (e) {
    if (e.status !== 403 && e.status !== 503) {
      throw new Error(friendlyUploadError(e, e.text));
    }

    await refreshServerSessionId();
    try {
      return await doFetch();
    } catch (e2) {
      throw new Error(friendlyUploadError(e2, e2.text));
    }
  }
}

export function friendlyUploadError(resp, rawText) {
  const text = rawText || "";
  const limitMb = Math.round(MAX_FILE_BYTES / 1024 / 1024);
  if (
    resp.status === 400 &&
    /Error parsing `multipart\/form-data` request/.test(text)
  ) {
    return `file exceeds the server upload limit (max ${limitMb} MB).`;
  }
  if (resp.status === 413 && /file too large/i.test(text)) {
    return `file too large (max ${limitMb} MB).`;
  }
  return `upload failed: ${resp.status} ${text.slice(0, 200)}`;
}

async function deleteDoc(id) {
  if (!isDocumentsEnabled()) return;
  const sid = await getServerSessionId();
  if (!sid) return;
  try {
    await api.del(`${DOCUMENTS_PATH}/${encodeURIComponent(id)}`, {
      headers: { [CHAT_SESSION_HEADER]: sid },
    });
  } catch (e) {
    if (e.status === 403 || e.status === 503) {
      await refreshServerSessionId();
      return deleteDoc(id);
    }
    showToast(`Delete failed: ${e.status}`, "error");
    return;
  }
  window.__nagentDocuments?.removeAnimated(id);
}

function renderList(docs) {
  window.__nagentDocuments?.setDocs(docs);
}

function prependRow(doc) {
  window.__nagentDocuments?.prepend(doc);
}

export function truncateNameIfOverflowing(nameEl) {
  if (!nameEl || !nameEl.isConnected) return;
  const full = nameEl.textContent;
  if (!full) return;
  if (nameEl.scrollWidth <= nameEl.clientWidth + 1) return;
  const dot = full.lastIndexOf(".");

  const ext = dot > 0 ? full.slice(dot) : "";
  const base = dot > 0 ? full.slice(0, dot) : full;

  let headLen = Math.max(1, Math.floor(base.length / 2));
  for (let i = 0; i < 8; i++) {
    const candidate = `${base.slice(0, headLen)}…${ext}`;
    nameEl.textContent = candidate;
    if (nameEl.scrollWidth <= nameEl.clientWidth + 1) return;
    headLen = Math.max(1, Math.floor(headLen * 0.7));
  }
}

function renderEmpty(message) {
  window.__nagentDocuments?.setDocs([], message || "Drag a PDF or text file here, or paste one.");
}

export function badgeFromMime(mime) {
  if (!mime) return "?";
  if (mime === "text/plain") return "TXT";
  if (mime === "application/pdf") return "PDF";
  return mime.split("/").pop().toUpperCase();
}

export function formatSize(bytes) {
  const n = Number(bytes) || 0;
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}
