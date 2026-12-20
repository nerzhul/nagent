import { t, onLangChange } from "/static/i18n.js";
import { showToast } from "/static/vue-support.js";
import { wireOnce } from "/static/wired.js";
import { parseHash } from "/static/router.js";
import { mode } from "/static/mode.js";
import { newSession, switchToSession } from "/static/chat/sessions.js";
import {
  PAGE_SIZE,
  browserErrorMessageKey,
  buildListParams,
  pagerStatus,
  detailContent,
  detailMetaParts,
  rowTitle,
  rowMeta,
  isDigestRow,
  exportFilename,
} from "/static/settings-memory-core.js";

const state = {
  tab: "personal",
  personal: { rows: [], total: 0, offset: 0, controller: null },
  projects: { rows: [], total: 0, offset: 0, projectKey: "", kind: "", controller: null },
  projectsLoaded: false,
  projectsListLoaded: false,
  detail: null,
  detailFamily: null,
  detailRevision: "",
  editMode: false,
};

function $(id) {
  return document.getElementById(id);
}

function csrf() {
  return window.nagentAuth?.csrfHeaders?.() || {};
}

function labels() {
  return {
    originAutomatic: t("settings.memory.originAutomatic"),
    originManual: t("settings.memory.originManual"),
    session: t("settings.memory.sessionLabel"),
    sourceUnavailable: t("settings.memory.sourceUnavailable"),
  };
}

function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text != null) node.textContent = text;
  return node;
}

function setStatus(id, text) {
  const node = $(id);
  if (node) node.textContent = text;
}

async function apiFetch(path, options) {
  return fetch(path, {
    credentials: "same-origin",
    cache: "no-store",
    ...options,
  });
}

function errorMessage(resp) {
  return t(browserErrorMessageKey(resp.status));
}

function setTab(tab) {
  state.tab = tab;
  const personalTab = $("memory-tab-personal");
  const projectsTab = $("memory-tab-projects");
  if (personalTab) personalTab.setAttribute("aria-selected", String(tab === "personal"));
  if (projectsTab) projectsTab.setAttribute("aria-selected", String(tab === "projects"));
  const personalPanel = $("memory-panel-personal");
  const projectsPanel = $("memory-panel-projects");
  if (personalPanel) personalPanel.hidden = tab !== "personal";
  if (projectsPanel) projectsPanel.hidden = tab !== "projects";
  closeDetail();
  if (tab === "projects") {
    if (!state.projectsLoaded) void loadProjects();
    if (!state.projectsListLoaded) {
      state.projectsListLoaded = true;
      void loadFamily("projects", true);
    }
  }
  mode.showSettingsSubtab(tab);
}

document.addEventListener("settingssectionchange", (e) => {
  const detail = e.detail || {};
  if (detail.section !== "memory") return;
  setTab(detail.subtab === "projects" ? "projects" : "personal");
});

function closeDetail() {
  state.detail = null;
  state.detailFamily = null;
  state.detailRevision = "";
  state.editMode = false;
  const detail = $("memory-detail");
  if (detail) detail.hidden = true;
  const form = $("memory-edit-form");
  if (form) form.hidden = true;
}

function renderPager(family) {
  const pager = $(`memory-${family}-pager`);
  const status = $(`memory-${family}-status`);
  if (!pager || !status) return;
  const bucket = state[family];
  if (bucket.rows.length === 0 && bucket.total === 0) {
    pager.hidden = true;
    return;
  }
  pager.hidden = false;
  status.textContent = pagerStatus(bucket.offset, bucket.rows.length, bucket.total);
  const prev = $(`memory-${family}-prev`);
  const next = $(`memory-${family}-next`);
  if (prev) prev.disabled = bucket.offset <= 0;
  if (next) next.disabled = bucket.offset + bucket.rows.length >= bucket.total;
}

function renderList(family) {
  const list = $(`memory-${family}-list`);
  if (!list) return;
  const bucket = state[family];
  list.textContent = "";
  if (bucket.rows.length === 0) {
    const li = el(
      "li",
      "memory-list-empty",
      family === "personal" ? t("settings.memory.emptyPersonal") : t("settings.memory.emptyProjects"),
    );
    list.appendChild(li);
    renderPager(family);
    return;
  }
  for (const row of bucket.rows) {
    const li = el("li", "memory-list-row");
    li.dataset.memoryId = row.id;
    li.appendChild(el("span", "memory-list-title", rowTitle(row, family)));
    li.appendChild(el("span", "memory-list-meta", rowMeta(row, family, labels())));
    const open = el("button", "ghost memory-row-open", t("settings.memory.open"));
    open.type = "button";
    open.addEventListener("click", () => void openDetail(family, row.id));
    li.appendChild(open);
    list.appendChild(li);
  }
  renderPager(family);
}

async function loadFamily(family, reset) {
  const bucket = state[family];
  if (reset) {
    bucket.offset = 0;
    if (bucket.controller) bucket.controller.abort();
  }
  bucket.controller = new AbortController();
  const q = ($(`memory-${family}-q`)?.value || "").trim();
  if (family === "projects") {
    bucket.projectKey = $("memory-project-select")?.value || "";
    bucket.kind = $("memory-kind-select")?.value || "";
  }
  const params = buildListParams(family, q, bucket.offset, bucket.projectKey, bucket.kind);
  const path = family === "personal" ? `/api/memories?${params}` : `/api/project-memories?${params}`;
  const list = $(`memory-${family}-list`);
  if (list) list.textContent = "";
  try {
    const resp = await apiFetch(path, { signal: bucket.controller.signal });
    if (!resp.ok) {
      if (resp.status !== 401) showToast(errorMessage(resp), "error");
      if (list) {
        const li = el("li", "memory-list-empty", errorMessage(resp));
        list.appendChild(li);
      }
      return;
    }
    const body = await resp.json();
    bucket.rows = Array.isArray(body?.data) ? body.data : [];
    bucket.total = typeof body?.total === "number" ? body.total : bucket.rows.length;
    renderList(family);
  } catch (e) {
    if (e && e.name === "AbortError") return;
    showToast(t("settings.memory.fetchError"), "error");
  }
}

async function loadProjects() {
  const select = $("memory-project-select");
  if (!select) return;
  try {
    const resp = await apiFetch("/api/project-memories/projects");
    if (!resp.ok) return;
    const body = await resp.json();
    const rows = Array.isArray(body?.data) ? body.data : [];
    const current = select.value;
    select.textContent = "";
    const all = el("option", null, t("settings.memory.allProjects"));
    all.value = "";
    select.appendChild(all);
    for (const row of rows) {
      const option = el(
        "option",
        null,
        `${row.project_label || row.project_key} (${row.count})`,
      );
      option.value = row.project_key;
      select.appendChild(option);
    }
    if (current && rows.some((r) => r.project_key === current)) {
      select.value = current;
    }
    state.projectsLoaded = true;
  } catch (_e) {
    state.projectsLoaded = true;
  }
}

async function openDetail(family, id) {
  closeDetail();
  const path = family === "personal" ? `/api/memories/${id}` : `/api/project-memories/${id}`;
  try {
    const resp = await apiFetch(path);
    if (!resp.ok) {
      if (resp.status === 422) {
        showToast(t("settings.memory.redacted"), "error");
      } else if (resp.status !== 401) {
        showToast(errorMessage(resp), "error");
      }
      return;
    }
    const detail = await resp.json();
    state.detail = detail;
    state.detailFamily = family;
    state.detailRevision = detail.revision || "";
    renderDetail();
  } catch (_e) {
    showToast(t("settings.memory.fetchError"), "error");
  }
}

function renderDetail() {
  const detail = state.detail;
  const family = state.detailFamily;
  if (!detail || !family) return;
  const panel = $("memory-detail");
  if (panel) panel.hidden = false;
  const title = $("memory-detail-title");
  if (title) {
    title.textContent =
      family === "personal"
        ? `${detail.subject} · ${detail.predicate}`
        : `${detail.project_label || detail.project_key} · ${detail.kind}`;
  }
  const meta = $("memory-detail-meta");
  if (meta) meta.textContent = detailMetaParts(detail, family, labels()).join(" · ");
  const content = $("memory-detail-content");
  if (content) content.textContent = detailContent(detail, family);
  const digest = family === "projects" && isDigestRow(detail);
  const summarize = $("memory-detail-summarize");
  if (summarize) summarize.hidden = !digest || !detail.source_session_id;
  const handoff = $("memory-detail-handoff");
  if (handoff) handoff.hidden = !digest || !detail.source_session_id;
  const kindField = $("memory-edit-kind");
  if (kindField) kindField.hidden = family !== "projects";
  const kindLabel = kindField ? kindField.previousElementSibling : null;
  if (kindLabel) kindLabel.hidden = family !== "projects";
  for (const field of ["subject", "predicate", "tags"]) {
    const input = $(`memory-edit-${field}`);
    const label = input ? input.previousElementSibling : null;
    if (input) input.hidden = family !== "personal";
    if (label) label.hidden = family !== "personal";
  }
  setStatus("memory-detail-status", "");
  if (state.editMode) fillEditForm();
}

function fillEditForm() {
  const detail = state.detail;
  const family = state.detailFamily;
  if (!detail || !family) return;
  const form = $("memory-edit-form");
  if (form) form.hidden = false;
  if (family === "personal") {
    $("memory-edit-subject").value = detail.subject || "";
    $("memory-edit-predicate").value = detail.predicate || "";
    $("memory-edit-tags").value = detail.tags || "";
    $("memory-edit-content").value = detail.value || "";
  } else {
    $("memory-edit-kind").value = detail.kind || "fact";
    $("memory-edit-content").value = detail.content || "";
  }
}

async function submitEdit(event) {
  event.preventDefault();
  const detail = state.detail;
  const family = state.detailFamily;
  if (!detail || !family) return;
  const content = $("memory-edit-content").value;
  let body;
  if (family === "personal") {
    body = {
      subject: $("memory-edit-subject").value.trim(),
      predicate: $("memory-edit-predicate").value.trim(),
      tags: $("memory-edit-tags").value.trim(),
      value: content,
      notes: detail.notes || null,
      confidence: detail.confidence ?? 1.0,
      expected_revision: state.detailRevision,
    };
  } else {
    body = {
      kind: $("memory-edit-kind").value,
      content: content,
      confidence: detail.confidence ?? 1.0,
      expected_revision: state.detailRevision,
    };
  }
  const path = family === "personal" ? `/api/memories/${detail.id}` : `/api/project-memories/${detail.id}`;
  try {
    const resp = await apiFetch(path, {
      method: "PATCH",
      headers: { "Content-Type": "application/json", ...csrf() },
      body: JSON.stringify(body),
    });
    if (resp.status === 409) {
      setStatus("memory-detail-status", t("settings.memory.stale"));
      return;
    }
    if (resp.status === 422) {
      setStatus("memory-detail-status", t("settings.memory.redacted"));
      return;
    }
    if (resp.status === 503) {
      setStatus("memory-detail-status", t("settings.memory.noKey"));
      return;
    }
    if (!resp.ok) {
      setStatus("memory-detail-status", errorMessage(resp));
      return;
    }
    const updated = await resp.json();
    state.detailRevision = updated.revision || state.detailRevision;
    state.editMode = false;
    const form = $("memory-edit-form");
    if (form) form.hidden = true;
    showToast(t("settings.memory.saved"), "success");
    await openDetail(family, detail.id);
    void loadFamily("personal", true);
    if (family === "projects") void loadFamily("projects", false);
  } catch (_e) {
    setStatus("memory-detail-status", t("settings.memory.fetchError"));
  }
}

async function forgetDetail() {
  const detail = state.detail;
  const family = state.detailFamily;
  if (!detail || !family) return;
  const question = isDigestRow(detail)
    ? t("settings.memory.forgetConfirmDigest")
    : t("settings.memory.forgetConfirm");
  if (!(await window.nagentConfirm(question))) return;
  const path = family === "personal" ? `/api/memories/${detail.id}` : `/api/project-memories/${detail.id}`;
  try {
    const resp = await apiFetch(path, { method: "DELETE", headers: csrf() });
    if (!resp.ok && resp.status !== 404) {
      showToast(errorMessage(resp), "error");
      return;
    }
    closeDetail();
    void loadFamily("personal", true);
    if (family === "projects") void loadFamily("projects", false);
  } catch (_e) {
    showToast(t("settings.memory.fetchError"), "error");
  }
}

async function regenerateDigest() {
  const detail = state.detail;
  if (!detail || state.detailFamily !== "projects" || !detail.source_session_id) return;
  setStatus("memory-detail-status", t("settings.memory.loading"));
  try {
    const resp = await apiFetch(
      `/v1/chat/session/${encodeURIComponent(detail.source_session_id)}/digest`,
      { method: "POST", headers: csrf(), body: "{}" },
    );
    if (resp.status === 409) {
      const body = await resp.json().catch(() => null);
      const raw = String(body?.error || "");
      let message = t("settings.memory.memoryDisabled");
      if (raw.includes("no messages")) message = t("settings.memory.noMessages");
      else if (raw.includes("project")) message = t("settings.memory.noProject");
      setStatus("memory-detail-status", message);
      return;
    }
    if (resp.status === 503) {
      setStatus("memory-detail-status", t("settings.memory.unavailable"));
      return;
    }
    if (!resp.ok) {
      setStatus("memory-detail-status", t("settings.memory.digestFailed"));
      return;
    }
    showToast(t("settings.memory.digestWritten"), "success");
    await loadFamily("projects", false);
    closeDetail();
  } catch (_e) {
    setStatus("memory-detail-status", t("settings.memory.digestFailed"));
  }
}

async function startHandoff() {
  const detail = state.detail;
  if (!detail || state.detailFamily !== "projects" || !detail.source_session_id) return;
  try {
    let sandboxId = null;
    const sourceResp = await apiFetch(
      `/v1/chat/session/${encodeURIComponent(detail.source_session_id)}`,
    );
    if (sourceResp.ok) {
      const source = await sourceResp.json();
      sandboxId = source.sandbox_id || null;
    }
    const session = await newSession();
    if (sandboxId && session?.serverId) {
      await apiFetch(`/v1/chat/session/${encodeURIComponent(session.serverId)}`, {
        method: "PATCH",
        headers: { "Content-Type": "application/json", ...csrf() },
        body: JSON.stringify({ sandbox: sandboxId }),
      });
    }
    showToast(t("settings.memory.handoffStarted"), "success");
    if (session?.id) switchToSession(session.id);
  } catch (_e) {
    showToast(t("settings.memory.fetchError"), "error");
  }
}

async function exportMarkdown() {
  const projectKey = $("memory-project-select")?.value || "";
  if (!projectKey) {
    showToast(t("settings.memory.noProject"), "error");
    return;
  }
  try {
    const resp = await apiFetch(
      `/api/project-memories/export?project_key=${encodeURIComponent(projectKey)}&format=markdown`,
    );
    if (!resp.ok) {
      showToast(errorMessage(resp), "error");
      return;
    }
    const blob = await resp.blob();
    const filename = exportFilename(resp.headers.get("Content-Disposition"));
    const url = URL.createObjectURL(blob);
    const anchor = el("a");
    anchor.href = url;
    anchor.download = filename;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    URL.revokeObjectURL(url);
  } catch (_e) {
    showToast(t("settings.memory.fetchError"), "error");
  }
}

function wireMemoryBrowser() {
  const root = $("memory-browser");
  if (!root) return;
  wireOnce(root, () => {
    $("memory-tab-personal")?.addEventListener("click", () => setTab("personal"));
    $("memory-tab-projects")?.addEventListener("click", () => setTab("projects"));

    const route = parseHash();
    if (route.mode === "settings" && route.section === "memory" && route.subtab === "projects") {
      setTab("projects");
    }

    let personalTimer = null;
    $("memory-personal-q")?.addEventListener("input", () => {
      if (personalTimer) clearTimeout(personalTimer);
      personalTimer = setTimeout(() => void loadFamily("personal", true), 300);
    });
    $("memory-personal-refresh")?.addEventListener("click", () => void loadFamily("personal", true));
    $("memory-personal-prev")?.addEventListener("click", () => {
      state.personal.offset = Math.max(0, state.personal.offset - PAGE_SIZE);
      void loadFamily("personal", false);
    });
    $("memory-personal-next")?.addEventListener("click", () => {
      state.personal.offset += PAGE_SIZE;
      void loadFamily("personal", false);
    });

    let projectsTimer = null;
    $("memory-projects-q")?.addEventListener("input", () => {
      if (projectsTimer) clearTimeout(projectsTimer);
      projectsTimer = setTimeout(() => void loadFamily("projects", true), 300);
    });
    $("memory-projects-refresh")?.addEventListener("click", () => void loadFamily("projects", true));
    $("memory-project-select")?.addEventListener("change", () => void loadFamily("projects", true));
    $("memory-kind-select")?.addEventListener("change", () => void loadFamily("projects", true));
    $("memory-projects-prev")?.addEventListener("click", () => {
      state.projects.offset = Math.max(0, state.projects.offset - PAGE_SIZE);
      void loadFamily("projects", false);
    });
    $("memory-projects-next")?.addEventListener("click", () => {
      state.projects.offset += PAGE_SIZE;
      void loadFamily("projects", false);
    });
    $("memory-projects-export")?.addEventListener("click", () => void exportMarkdown());

    $("memory-detail-close")?.addEventListener("click", closeDetail);
    $("memory-detail-edit")?.addEventListener("click", () => {
      state.editMode = !state.editMode;
      if (state.editMode) {
        fillEditForm();
      } else {
        const form = $("memory-edit-form");
        if (form) form.hidden = true;
      }
    });
    $("memory-edit-cancel")?.addEventListener("click", () => {
      state.editMode = false;
      const form = $("memory-edit-form");
      if (form) form.hidden = true;
    });
    $("memory-edit-form")?.addEventListener("submit", submitEdit);
    $("memory-detail-forget")?.addEventListener("click", forgetDetail);
    $("memory-detail-summarize")?.addEventListener("click", regenerateDigest);
    $("memory-detail-handoff")?.addEventListener("click", startHandoff);

    $("chat-memory-browser-link")?.addEventListener("click", () => {
      document.dispatchEvent(
        new CustomEvent("nagent:settings-section-request", {
          detail: { section: "memory" },
        }),
      );
    });

    onLangChange(() => {
      renderList("personal");
      renderList("projects");
      if (state.detail) renderDetail();
    });

    void loadProjects();
    void loadFamily("personal", true);
  });
}

window.addEventListener("app-shell-mounted", wireMemoryBrowser);
if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", wireMemoryBrowser);
} else {
  wireMemoryBrowser();
}