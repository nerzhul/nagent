import {
  uploadFileInBackground,
  MAX_FILE_BYTES,
  MAX_IMAGE_BYTES,
  IMAGE_EXTENSIONS,
  isImageMime,
  ACCEPTED_EXTENSIONS,
} from "/static/documents.js";
import * as Documents from "/static/documents.js";
import { getServerSessionId } from "/static/chat.js";
import { showToast } from "/static/vue-support.js";
import { feature, subscribeFeatures } from "/static/chat/features.js";
import { humanSize, mimeBadgeClass, mimeLabel } from "/static/attachment-format.js";
import { isAttachViewReady, setAttachSlots } from "/static/composer-attachments-view.js";

const pending = [];
let uidCounter = 0;
let mounted = false;
let trayEl = null;
let streaming = false;

const isEnabled = () => feature("documents") && mounted;

function guessMime(name) {
  const ext = (name.split(".").pop() || "").toLowerCase();
  if (ext === "pdf") return "application/pdf";
  if (ext === "md") return "text/markdown";
  if (ext === "log") return "text/plain";
  if (ext === "png") return "image/png";
  if (ext === "jpg" || ext === "jpeg") return "image/jpeg";
  if (ext === "webp") return "image/webp";
  if (ext === "gif") return "image/gif";
  return "text/plain";
}

function resolveTray() {
  return document.getElementById("chat-attach-chips");
}

function notify() {
  const tray = resolveTray();
  if (!tray) return;
  trayEl = tray;
  renderTray();

  tray.toggleAttribute("hidden", !feature("documents") || pending.length === 0);
}

function renderTray() {
  if (isAttachViewReady()) {
    setAttachSlots(pending);
    return;
  }
  if (!trayEl) return;
  trayEl.innerHTML = "";
  if (!pending.length) return;
  const frag = document.createDocumentFragment();
  for (const slot of pending) {
    frag.appendChild(buildTrayChip(slot));
  }
  trayEl.appendChild(frag);
}

function buildTrayChip(slot) {
  const li = document.createElement("li");
  li.className = "chat-attach-chip";
  if (slot.status === "uploading") li.classList.add("chat-attach-chip--uploading");
  if (slot.status === "error") li.classList.add("chat-attach-chip--error");
  if (slot.id) li.dataset.docId = slot.id;

  if (slot.dataUrl) {
    const thumb = document.createElement("img");
    thumb.className = "chat-attach-chip-thumb";
    thumb.src = slot.dataUrl;
    thumb.alt = "";
    li.appendChild(thumb);
  }

  const badge = document.createElement("span");
  badge.className = mimeBadgeClass(slot.mime);
  badge.textContent = mimeLabel(slot.mime);

  const label = document.createElement("span");
  label.className = "chat-attach-chip-name";
  label.textContent = slot.name;

  const meta = document.createElement("span");
  meta.className = "chat-attach-chip-meta";
  meta.textContent = slot.status === "error"
    ? (slot.error || "Upload failed")
    : humanSize(slot.size);

  const remove = document.createElement("button");
  remove.type = "button";
  remove.className = "chat-attach-chip-remove";
  remove.setAttribute("aria-label", `Remove ${slot.name}`);
  remove.title = "Remove";
  remove.textContent = "\u00d7";
  remove.addEventListener("click", () => removePending(slot));

  li.append(badge, label, meta, remove);
  return li;
}

function removePending(slot) {
  const idx = pending.indexOf(slot);
  if (idx < 0) return;
  pending.splice(idx, 1);
  notify();
}

async function stageFile(file) {
  if (!isEnabled()) {
    showToast("Documents feature is disabled on this server.", "error");
    return;
  }
  const ext = (file.name.split(".").pop() || "").toLowerCase();
  if (!ACCEPTED_EXTENSIONS.includes(ext)) {
    showToast(`Unsupported file type: .${ext}`, "error");
    return;
  }
  const cap = IMAGE_EXTENSIONS.includes(ext) ? MAX_IMAGE_BYTES : MAX_FILE_BYTES;
  if (file.size > cap) {
    showToast(
      `File too large (max ${Math.round(cap / 1024 / 1024)} MB).`,
      "error",
    );
    return;
  }
  const slot = {
    uid: ++uidCounter,
    file,
    status: "uploading",
    name: file.name,
    size: file.size,
    mime: file.type || guessMime(file.name),
  };
  pending.push(slot);
  console.debug("[attachments] staged", slot.name, slot.size, "pending=", pending.length);
  notify();
  try {
    const sid = await getServerSessionId();
    if (!sid) throw new Error("No chat session bound");
    const doc = await uploadFileInBackground(file, { sessionId: sid });
    slot.id = doc.id;
    slot.status = "done";
    slot.serverName = doc.name;
    if (isImageMime(slot.mime) && typeof doc.data_url === "string") {
      slot.dataUrl = doc.data_url;
    }

    Documents.refresh?.();
  } catch (e) {
    slot.status = "error";
    slot.error = e.message || "Upload failed";
    showToast(slot.error, "error");
  }
  notify();
}

function consumeOnSend() {
  const ready = pending.filter((p) => p.status === "done" && p.id);
  const inFlight = pending.filter((p) => p.status !== "done");

  pending.length = 0;
  pending.push(...inFlight);
  notify();
  if (!ready.length) return { hint: "", summaries: [], imageMarkers: [] };
  const images = ready.filter((p) => isImageMime(p.mime) || p.dataUrl);
  const docs = ready.filter((p) => !images.includes(p));
  const imageMarkers = images.map((p) => `[image:${p.id}]`);
  const lines = docs.map((p) =>
    `- ${p.serverName || p.name} (id=${p.id}, size=${p.size}B)`,
  );
  const hint = docs.length
    ? [
        "[Attachments uploaded by the user this turn. Call `read_document` with `name=<id>` to read any you need.]",
        ...lines,
      ].join("\n")
    : "";
  const summaries = ready.map((p) => ({
    id: p.id,
    name: p.serverName || p.name,
    mime: p.mime,
    size_bytes: p.size,
    ...(p.dataUrl ? { data_url: p.dataUrl } : {}),
  }));
  return { hint, summaries, imageMarkers };
}

function reset() {
  pending.length = 0;
  notify();
}

function applyGate() {
  const btn = document.getElementById("chat-attach-btn");
  const tray = resolveTray();
  if (!btn || !tray) return;
  const on = feature("documents");
  btn.toggleAttribute("hidden", !on);

  tray.toggleAttribute("hidden", !on || pending.length === 0);
  trayEl = tray;
}

let _wiredForm = null;
function wireOnce() {
  if (typeof window.File === "undefined" || typeof window.FormData === "undefined") {
    return;
  }
  const form = document.getElementById("chat-form");
  const btn = document.getElementById("chat-attach-btn");
  const input = document.getElementById("chat-attach-input");
  const tray = document.getElementById("chat-attach-chips");
  if (!form || !btn || !input || !tray) return;
  if (_wiredForm === form) {
    trayEl = tray;
    mounted = true;
    return;
  }
  _wiredForm = form;
  trayEl = tray;
  mounted = true;
  console.debug("[attachments] wiring drop zone on form", form);

  btn.addEventListener("click", () => {
    if (btn.hasAttribute("disabled")) return;
    input.click();
  });
  input.addEventListener("change", () => {
    const files = Array.from(input.files || []);
    if (!files.length) return;
    for (const f of files) stageFile(f);

    input.value = "";
  });

  for (const region of [form, tray]) {
    region.addEventListener("dragover", (e) => {
      if (!isEnabled()) return;
      if (!e.dataTransfer?.types?.includes("Files")) return;
      e.preventDefault();
      region.classList.add("is-dragover");
    });
    region.addEventListener("dragleave", (e) => {
      if (e.target === region) region.classList.remove("is-dragover");
    });
    region.addEventListener("drop", (e) => {
      region.classList.remove("is-dragover");
      if (!isEnabled()) return;
      const files = Array.from(e.dataTransfer?.files || []);
      if (!files.length) return;
      e.preventDefault();
      for (const f of files) stageFile(f);
    });
  }

  window.addEventListener("chat-stream-state", (e) => {
    streaming = e.detail?.streaming === true;
    btn.toggleAttribute("disabled", streaming);
    tray.classList.toggle("is-locked", streaming);
  });
}

window.addEventListener("app-shell-mounted", () => {
  wireOnce();
  applyGate();
});

document.addEventListener("nagent:attach-remove", (e) => {
  const uid = e.detail?.uid;
  const idx = pending.findIndex((p) => p.uid === uid);
  if (idx < 0) return;
  pending.splice(idx, 1);
  notify();
});

subscribeFeatures(applyGate);

applyGate();

export function stage(files) {
  const list = Array.isArray(files) ? files : Array.from(files || []);
  return Promise.all(list.map((f) => stageFile(f))).then(() => {});
}

export {
  isEnabled,
  consumeOnSend,
  reset,
};
