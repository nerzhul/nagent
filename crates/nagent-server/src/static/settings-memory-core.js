export const PAGE_SIZE = 50;

export function browserErrorMessageKey(status) {
  if (status === 401) return "settings.memory.unavailable";
  if (status === 404) return "settings.memory.fetchError";
  if (status === 409) return "settings.memory.stale";
  if (status === 422) return "settings.memory.redacted";
  if (status === 503) return "settings.memory.noKey";
  return "settings.memory.fetchError";
}

export function buildListParams(family, q, offset, projectKey, kind) {
  const params = new URLSearchParams();
  const query = String(q || "").trim();
  if (query) params.set("q", query);
  if (family === "projects") {
    if (projectKey) params.set("project_key", projectKey);
    if (kind) params.set("kind", kind);
  }
  params.set("limit", String(PAGE_SIZE));
  params.set("offset", String(offset));
  return params.toString();
}

export function pagerStatus(offset, rowsLen, total) {
  if (total === 0) return "0 / 0";
  const from = offset + 1;
  const to = Math.min(offset + rowsLen, total);
  return `${from}–${to} / ${total}`;
}

export function detailContent(detail, family) {
  if (!detail) return "";
  if (family === "personal") {
    return [detail.value, detail.notes]
      .filter((s) => s != null && s !== "")
      .join("\n\n");
  }
  return detail.content || "";
}

export function detailMetaParts(detail, family, labels) {
  const parts = [];
  if (family === "personal") {
    if (detail.source_kind) parts.push(detail.source_kind);
    if (detail.tags) parts.push(detail.tags);
  } else {
    parts.push(
      detail.origin === "automatic" ? labels.originAutomatic : labels.originManual,
    );
    if (detail.source_session_id) {
      parts.push(
        `${labels.session} ${String(detail.source_session_id).slice(0, 8)}`,
      );
    } else {
      parts.push(labels.sourceUnavailable);
    }
  }
  parts.push(`conf. ${Number(detail.confidence ?? 1).toFixed(2)}`);
  return parts.filter(Boolean);
}

export function rowTitle(row, family) {
  if (family === "personal") {
    return `${row.subject || "?"} · ${row.predicate || "?"}`;
  }
  return row.project_label || row.project_key || "?";
}

export function rowMeta(row, family, labels) {
  if (family === "personal") {
    return [row.source_kind, row.tags].filter(Boolean).join(" · ");
  }
  const badges = [row.kind || "?"];
  badges.push(
    row.origin === "automatic" ? labels.originAutomatic : labels.originManual,
  );
  return badges.join(" · ");
}

export function isDigestRow(row) {
  return !!row && row.kind === "digest";
}

export function exportFilename(disposition) {
  const match = String(disposition || "").match(/filename="?([^"]+)"?/);
  return match ? match[1] : "project-memories.md";
}