export function humanSize(bytes) {
  if (!Number.isFinite(bytes)) return "";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function mimeBadgeClass(mime) {
  const m = (mime || "").toLowerCase();
  if (m.includes("pdf")) return "chat-attach-chip-mime chat-attach-chip-mime--pdf";
  if (m.includes("markdown")) return "chat-attach-chip-mime chat-attach-chip-mime--md";
  if (m.includes("log")) return "chat-attach-chip-mime chat-attach-chip-mime--log";
  if (m.startsWith("image/")) return "chat-attach-chip-mime chat-attach-chip-mime--img";
  return "chat-attach-chip-mime chat-attach-chip-mime--txt";
}

export function mimeLabel(mime) {
  const cls = mimeBadgeClass(mime);
  if (cls.endsWith("--pdf")) return "PDF";
  if (cls.endsWith("--md")) return "MD";
  if (cls.endsWith("--log")) return "LOG";
  if (cls.endsWith("--img")) {
    const sub = (mime || "").split("/")[1] || "image";
    return sub === "jpeg" ? "JPG" : sub.toUpperCase();
  }
  return "TXT";
}

export function renderChips(containerEl, summaries) {
  if (!containerEl) return;
  containerEl.innerHTML = "";
  if (!Array.isArray(summaries) || !summaries.length) return;
  const frag = document.createDocumentFragment();
  for (const s of summaries) {
    const li = document.createElement("li");
    li.className = "chat-attach-chip";
    if (s.id) li.dataset.docId = s.id;
    if (typeof s.data_url === "string" && s.data_url.startsWith("data:image/")) {
      const thumb = document.createElement("img");
      thumb.className = "chat-attach-chip-thumb";
      thumb.src = s.data_url;
      thumb.alt = "";
      li.appendChild(thumb);
    }
    const badge = document.createElement("span");
    badge.className = mimeBadgeClass(s.mime);
    badge.textContent = mimeLabel(s.mime);
    const label = document.createElement("span");
    label.className = "chat-attach-chip-name";
    label.textContent = s.name;
    const meta = document.createElement("span");
    meta.className = "chat-attach-chip-meta";
    meta.textContent = humanSize(s.size_bytes);

    li.append(badge, label, meta);
    frag.append(li);
  }
  containerEl.append(frag);
}
