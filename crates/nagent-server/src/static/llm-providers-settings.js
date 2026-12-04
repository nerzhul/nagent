const LIST_ID = "llm-providers-list";
const FORM_ID = "llm-provider-add-form";
const STATUS_ID = "llm-providers-status";

const CATALOG = [
  {
    id: "openai",
    label: "OpenAI",
    base_url: "https://api.openai.com/v1",
    editable_base_url: false,
    key_hint: "sk-…",
    docs_url: "https://platform.openai.com/docs/api-reference",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    base_url: "https://api.anthropic.com",
    editable_base_url: false,
    key_hint: "sk-ant-…",
    docs_url: "https://docs.anthropic.com/en/api/getting-started",
  },
  {
    id: "mistral",
    label: "Mistral",
    base_url: "https://api.mistral.ai/v1",
    editable_base_url: false,
    key_hint: "Mistral API key",
    docs_url: "https://docs.mistral.ai/api/",
  },
  {
    id: "openai_compatible",
    label: "OpenAI-compatible",
    base_url: "",
    editable_base_url: true,
    key_hint: "API key (optional for self-hosted)",
    docs_url: "",
  },
];

const EDITABLE_BASE_URL_KINDS = ["ollama", "openai_compatible"];

const FEATURED_KINDS = ["openai", "anthropic", "mistral"];

let editorHost = null;
let drawerState = null;

function kindDefaults(kind) {
  return CATALOG.find((c) => c.id === kind) || null;
}

function csrfHeaders() {
  return window.nagentAuth?.csrfHeaders?.() || undefined;
}

let editorForm = null;

function formEls() {
  const form = editorForm || document.getElementById(FORM_ID);
  if (!form) return null;
  editorForm = form;
  return {
    form,
    name: form.querySelector("#llm-provider-name"),
    kind: form.querySelector("#llm-provider-kind"),
    baseUrl: form.querySelector("#llm-provider-base-url"),
    apiKey: form.querySelector("#llm-provider-api-key"),
    listBtn: form.querySelector("#llm-provider-list-models"),
    model: form.querySelector("#llm-provider-model"),
    visibleField: form.querySelector("#llm-provider-visible-field"),
    visibleList: form.querySelector("#llm-provider-visible-list"),
    modelFilter: form.querySelector("#llm-provider-model-filter"),
    enabled: form.querySelector("#llm-provider-enabled"),
    submit: form.querySelector("#llm-provider-submit"),
  };
}

let providersCache = [];

function parseVisible(raw) {
  try {
    const v = JSON.parse(raw);
    if (v === "all") return null;
    if (Array.isArray(v)) return v;
  } catch (_) { /* fall through */ }
  return null;
}

function setStatus(msg, isError) {
  const inDrawer = Boolean(drawerState) && editorHost?.isConnected;
  const ids = inDrawer ? [STATUS_ID] : ["llm-providers-page-status"];
  for (const id of ids) {
    const el = document.getElementById(id);
    if (!el) continue;
    el.hidden = !msg;
    el.textContent = msg || "";
    el.classList.toggle("error", Boolean(isError));
  }
}

async function api(method, uri, body) {
  const resp = await fetch(uri, {
    method,
    headers: { ...(csrfHeaders() || {}), ...(body ? { "Content-Type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (resp.status === 204) return null;
  const text = await resp.text();
  const json = text ? JSON.parse(text) : null;
  if (!resp.ok) {
    const msg = json && typeof json === "string" ? json : (json?.error || resp.statusText);
    throw new Error(msg || `HTTP ${resp.status}`);
  }
  return json;
}

function visibleModelsLabel(raw) {
  try {
    const v = JSON.parse(raw);
    if (v === "all") return "all models";
    if (Array.isArray(v)) return v.length === 0 ? "no models" : `${v.length} selected`;
  } catch (_) { /* fall through */ }
  return raw;
}

function kindMatches(rowKind, catalogId) {
  return rowKind.replace(/-/g, "_") === catalogId;
}

function renderFeatured(providers) {
  const list = document.getElementById("llm-providers-featured");
  if (!list) return;
  list.innerHTML = "";
  for (const entry of CATALOG) {
    const li = document.createElement("li");
    li.className = "settings-integration-row";
    li.dataset.kind = entry.id;

    const header = document.createElement("div");
    header.className = "settings-integration-header";

    const titleGroup = document.createElement("div");
    titleGroup.className = "settings-integration-title";
    const icon = document.createElement("span");
    icon.className = "settings-integration-icon";
    icon.textContent = "•";
    icon.setAttribute("aria-hidden", "true");
    titleGroup.appendChild(icon);
    const label = document.createElement("span");
    label.className = "settings-integration-label";
    label.textContent = entry.label;
    titleGroup.appendChild(label);
    header.appendChild(titleGroup);

    const actions = document.createElement("div");
    actions.className = "settings-integration-actions";
    const row =
      providers.find(
        (p) => p.scope === "user" && kindMatches(p.kind, entry.id),
      ) || providers.find((p) => kindMatches(p.kind, entry.id));

    const status = document.createElement("span");
    status.className = `settings-integration-status${row ? " is-configured" : " is-unconfigured"}`;
    if (!row) {
      status.textContent = "Not configured";
    } else if (row.scope === "user") {
      const userRows = providers.filter((p) => p.scope === "user" && kindMatches(p.kind, entry.id));
      status.textContent = [
        row.has_api_key ? "key saved" : "no key",
        row.enabled ? "" : "disabled",
        userRows.length > 1 ? `+${userRows.length - 1} more` : "",
      ].filter(Boolean).join(" · ");
    } else {
      status.textContent = "managed by the operator";
    }
    actions.appendChild(status);

    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = row ? "ghost" : "primary";
    btn.textContent = row ? "Edit" : "Add";
    btn.dataset.llmProviderKind = entry.id;
    actions.appendChild(btn);
    header.appendChild(actions);

    li.appendChild(header);
    list.appendChild(li);
  }
}

function renderCustom(providers) {
  const list = document.getElementById(LIST_ID);
  if (!list) return;
  list.innerHTML = "";
  const rows = providers.filter(
    (p) => p.scope === "user" && !FEATURED_KINDS.includes(p.kind),
  );
  if (rows.length === 0) {
    const li = document.createElement("li");
    li.className = "chat-integrations-empty";
    li.textContent = "No custom provider yet — add Ollama or any OpenAI-compatible endpoint.";
    list.appendChild(li);
    return;
  }
  for (const p of rows) {
    const li = document.createElement("li");
    li.className = "settings-integration-row";
    li.dataset.providerId = p.id;

    const header = document.createElement("div");
    header.className = "settings-integration-header";

    const titleGroup = document.createElement("div");
    titleGroup.className = "settings-integration-title";
    const name = document.createElement("span");
    name.className = "settings-integration-label";
    name.textContent = p.id;
    titleGroup.appendChild(name);

    const kind = document.createElement("span");
    kind.className = "llm-provider-scope llm-provider-scope--user";
    kind.textContent = p.kind;
    titleGroup.appendChild(kind);
    header.appendChild(titleGroup);

    const actions = document.createElement("div");
    actions.className = "settings-integration-actions";

    const status = document.createElement("span");
    status.className = "settings-integration-status is-configured";
    status.textContent = [
      p.base_url,
      p.default_model,
      visibleModelsLabel(p.visible_models),
      p.has_api_key ? "key saved" : "no key",
      p.enabled ? "" : "disabled",
    ].filter(Boolean).join(" · ");
    actions.appendChild(status);

    const edit = document.createElement("button");
    edit.type = "button";
    edit.className = "ghost";
    edit.textContent = "Edit";
    edit.dataset.llmProviderEdit = p.id;
    actions.appendChild(edit);

    const del = document.createElement("button");
    del.type = "button";
    del.className = "ghost danger";
    del.textContent = "Delete";
    del.dataset.llmProviderDelete = p.id;
    actions.appendChild(del);

    header.appendChild(actions);
    li.appendChild(header);
    list.appendChild(li);
  }
}

function renderProviders(providers) {
  renderFeatured(providers);
  renderCustom(providers);
}

function openProviderDrawer(title, subtitle) {
  closeProviderDrawer();
  editorHost = document.getElementById("llm-provider-editor") || editorHost;
  if (!editorHost) return null;
  const previouslyFocused = document.activeElement;
  const overlay = document.createElement("div");
  overlay.className = "chat-integration-overlay";
  const drawer = document.createElement("div");
  drawer.className = "chat-integration-drawer";
  drawer.setAttribute("role", "dialog");
  drawer.setAttribute("aria-modal", "true");
  drawer.setAttribute("aria-label", title);

  let closed = false;
  const finishClose = () => {
    if (!overlay.isConnected) return;
    overlay.remove();
    if (previouslyFocused && typeof previouslyFocused.focus === "function") {
      previouslyFocused.focus();
    }
  };
  const close = () => {
    if (closed) return;
    closed = true;
    document.removeEventListener("keydown", onKeydown, true);
    drawerState = null;
    resetForm();
    const statusEl = document.getElementById(STATUS_ID);
    if (statusEl) {
      statusEl.hidden = true;
      statusEl.textContent = "";
    }
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      finishClose();
      return;
    }
    overlay.classList.add("is-closing");
    setTimeout(finishClose, 260);
  };
  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  drawerState = { close };

  const head = document.createElement("div");
  head.className = "chat-integration-drawer-head";
  const titleRow = document.createElement("div");
  titleRow.className = "chat-integration-drawer-title-row";
  const h3 = document.createElement("h3");
  h3.textContent = title;
  const subtitleEl = document.createElement("span");
  subtitleEl.className = "chat-integration-drawer-subtitle";
  subtitleEl.textContent = subtitle;
  h3.appendChild(subtitleEl);
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "chat-integration-drawer-close";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.textContent = "×";
  closeBtn.addEventListener("click", close);
  titleRow.append(h3, closeBtn);
  head.appendChild(titleRow);
  drawer.appendChild(head);

  const body = document.createElement("div");
  body.className = "chat-integration-drawer-body";
  editorHost.hidden = false;
  body.appendChild(editorHost);
  drawer.appendChild(body);

  overlay.appendChild(drawer);
  document.body.appendChild(overlay);
  document.addEventListener("keydown", onKeydown, true);
  return { drawer, close };
}

function closeProviderDrawer() {
  if (drawerState) drawerState.close();
}

function drawerCatalogSubtitle(kind) {
  const entry = kindDefaults(kind);
  if (!entry) return "The API key is stored encrypted and never displayed.";
  return entry.docs_url
    ? `${entry.label} — the API key is stored encrypted and never displayed.`
    : "Point at any server speaking the OpenAI wire protocol. The API key is optional for self-hosted endpoints.";
}

function openFormForKind(kind) {
  const els = formEls();
  if (!els) return;
  const entry = kindDefaults(kind);
  openProviderDrawer(
    kind === "internal" ? "Internal provider" : `Add ${entry ? entry.label : kind}`,
    drawerCatalogSubtitle(kind),
  );
  resetForm();
  els.form.hidden = false;
  els.kind.value = kind;
  applyKindDefaults();
  els.apiKey.focus();
}

async function load() {
  try {
    const data = await api("GET", "/api/llm/providers");
    providersCache = data.providers || [];
    renderProviders(providersCache);
    setStatus("");
  } catch (e) {
    for (const id of ["llm-providers-featured", LIST_ID]) {
      const list = document.getElementById(id);
      if (list) {
        list.innerHTML = "";
        const li = document.createElement("li");
        li.className = "chat-integrations-empty";
        li.textContent = `Could not load providers: ${e.message}`;
        list.appendChild(li);
      }
    }
    setStatus(`Could not load providers: ${e.message}`, true);
  }
}

function applyKindDefaults() {
  const els = formEls();
  if (!els) return;
  const kind = els.kind.value;
  const known = kindDefaults(kind);
  if (EDITABLE_BASE_URL_KINDS.includes(kind)) {
    els.baseUrl.readOnly = false;
    els.baseUrl.value = els.baseUrl.value || (known ? known.base_url : "");
    els.baseUrl.placeholder = kind === "ollama" ? "http://localhost:11434" : "https://your-endpoint/v1";
  } else {
    els.baseUrl.readOnly = true;
    els.baseUrl.value = known ? known.base_url : "";
  }
}

let modelChoices = [];

function fillModelChoices(models, selected, visibleRaw) {
  const els = formEls();
  if (!els) return;
  modelChoices = models;
  els.modelFilter.hidden = models.length <= 12;
  els.modelFilter.value = "";
  renderModelChoices(selected, visibleRaw);
}

function renderModelChoices(selected, visibleRaw) {
  const els = formEls();
  if (!els) return;
  const q = els.modelFilter.value.trim().toLowerCase();
  const models = q
    ? modelChoices.filter((m) => m.toLowerCase().includes(q))
    : modelChoices;
  els.model.innerHTML = "";
  if (!models.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = modelChoices.length
      ? "(no model matches the filter)"
      : "(upstream returned no models)";
    els.model.appendChild(opt);
  }
  for (const m of models) {
    const opt = document.createElement("option");
    opt.value = m;
    opt.textContent = m;
    els.model.appendChild(opt);
  }
  els.model.disabled = models.length === 0;
  if (selected && models.includes(selected)) els.model.value = selected;
  else if (models.length) els.model.value = models[0];

  const visible = parseVisible(visibleRaw);
  els.visibleList.innerHTML = "";
  for (const m of models) {
    const label = document.createElement("label");
    label.className = "llm-provider-visible-item";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.value = m;
    cb.checked = visible === null || visible.includes(m);
    label.appendChild(cb);
    label.appendChild(document.createTextNode(m));
    els.visibleList.appendChild(label);
  }
  els.visibleField.disabled = modelChoices.length === 0;
}

async function listModels() {
  const els = formEls();
  if (!els) return;
  setStatus("Fetching models…");
  els.listBtn.disabled = true;
  try {
    const editing = els.form.dataset.editing || null;
    let data;
    if (editing && editing !== "internal" && !els.apiKey.value) {
      data = await api("GET", `/api/llm/providers/${encodeURIComponent(editing)}/models`);
    } else {
      data = await api("POST", "/api/llm/providers/probe-models", {
        kind: els.kind.value,
        base_url: els.baseUrl.value.trim(),
        api_key: els.apiKey.value || undefined,
      });
    }
    fillModelChoices(data.models || [], els.model.dataset.saved || "", els.form.dataset.visible || '"all"');
    setStatus(data.models?.length ? `${data.models.length} models loaded.` : "Upstream returned no models.");
  } catch (e) {
    setStatus(e.message, true);
  } finally {
    els.listBtn.disabled = false;
  }
}

function collectVisibleModels() {
  const els = formEls();
  if (!els || els.visibleField.disabled) return "all";
  const checked = Array.from(els.visibleList.querySelectorAll("input:checked")).map((c) => c.value);
  const all = Array.from(els.visibleList.querySelectorAll("input")).map((c) => c.value);
  if (checked.length === all.length) return "all";
  return checked;
}

function resetForm() {
  const els = formEls();
  if (!els) return;
  els.form.reset();
  delete els.form.dataset.editing;
  delete els.form.dataset.visible;
  els.name.disabled = false;
  els.kind.disabled = false;
  els.baseUrl.disabled = false;
  els.apiKey.disabled = false;
  els.listBtn.disabled = false;
  els.enabled.checked = true;
  els.submit.textContent = "Add provider";
  if (els.modelFilter) {
    els.modelFilter.hidden = true;
    els.modelFilter.value = "";
  }
  applyKindDefaults();
  fillModelChoices([], "");
}

async function editProvider(id) {
  const p = providersCache.find((x) => x.id === id);
  const els = formEls();
  if (!p || !els) return;
  openProviderDrawer(
    p.scope === "internal" ? "Internal provider" : `Edit ${p.id}`,
    drawerCatalogSubtitle(p.kind),
  );
  els.form.dataset.editing = p.id;
  els.form.dataset.visible = p.visible_models;
  els.enabled.checked = p.enabled;
  els.submit.textContent = "Save changes";
  els.form.hidden = false;
  if (p.scope === "internal") {
    els.name.value = p.id;
    els.name.disabled = true;
    els.kind.disabled = true;
    els.baseUrl.value = p.base_url;
    els.baseUrl.disabled = true;
    els.apiKey.value = "";
    els.apiKey.disabled = true;
    els.apiKey.placeholder = "managed by the server operator";
    els.listBtn.disabled = true;
    setStatus("Fetching internal models…");
    try {
      const data = await api("GET", "/api/llm/providers/internal/models");
      fillModelChoices(data.models || [], p.default_model, p.visible_models);
      els.model.disabled = true;
      setStatus("");
    } catch (e) {
      setStatus(e.message, true);
    }
    return;
  }
  els.name.value = p.id;
  els.name.disabled = false;
  els.kind.value = p.kind;
  els.baseUrl.readOnly = !EDITABLE_BASE_URL_KINDS.includes(p.kind);
  els.baseUrl.value = p.base_url;
  els.apiKey.value = "";
  els.apiKey.placeholder = p.has_api_key ? "API key (saved — leave empty to keep)" : "API key (stored encrypted)";
  els.model.dataset.saved = p.default_model;
  setStatus("Fetching saved provider models…");
  try {
    const data = await api("GET", `/api/llm/providers/${encodeURIComponent(p.id)}/models`);
    fillModelChoices(data.models || [], p.default_model, p.visible_models);
    setStatus(data.models?.length ? `${data.models.length} models loaded.` : "Upstream returned no models.");
  } catch (e) {
    fillModelChoices([], p.default_model, p.visible_models);
    setStatus(`Could not list saved models (${e.message}) — List models re-probes with the fields above.`, true);
  }
}

async function submitForm(ev) {
  ev.preventDefault();
  const els = formEls();
  if (!els) return;
  const editing = els.form.dataset.editing || null;
  let body;
  if (editing === "internal") {
    body = {
      visible_models: collectVisibleModels(),
      enabled: els.enabled.checked,
    };
  } else {
    const model = els.model.value;
    if (!model) {
      setStatus("Pick a default model first (List models).", true);
      return;
    }
    body = {
      name: els.name.value.trim(),
      kind: els.kind.value,
      base_url: els.baseUrl.value.trim(),
      default_model: model,
      visible_models: collectVisibleModels(),
      enabled: els.enabled.checked,
    };
    if (els.apiKey.value) body.api_key = els.apiKey.value;
  }
  try {
    if (editing) {
      await api("PATCH", `/api/llm/providers/${encodeURIComponent(editing)}`, body);
    } else {
      await api("POST", "/api/llm/providers", body);
    }
    resetForm();
    closeProviderDrawer();
    setStatus(editing ? `Updated ${editing}.` : `Added ${body.name}.`);
    await load();
  } catch (e) {
    setStatus(e.message, true);
  }
}

document.addEventListener("change", (ev) => {
  if (ev.target && ev.target.id === "llm-provider-kind") applyKindDefaults();
  if (ev.target && ev.target.id === "llm-provider-model-filter") {
    const els = formEls();
    if (!els) return;
    renderModelChoices(els.model.value, els.form.dataset.visible || '"all"');
  }
});

document.addEventListener("input", (ev) => {
  if (ev.target && ev.target.id === "llm-provider-model-filter") {
    const els = formEls();
    if (!els) return;
    renderModelChoices(els.model.value, els.form.dataset.visible || '"all"');
  }
});

document.addEventListener("click", (ev) => {
  const btn = ev.target?.closest?.("#llm-provider-list-models");
  if (btn) {
    ev.preventDefault();
    listModels();
    return;
  }
  const cancelBtn = ev.target?.closest?.("#llm-provider-cancel");
  if (cancelBtn) {
    ev.preventDefault();
    closeProviderDrawer();
    return;
  }
  const addCustom = ev.target?.closest?.("#llm-provider-add-custom");
  if (addCustom) {
    ev.preventDefault();
    openFormForKind("openai_compatible");
    return;
  }
  const featured = ev.target?.closest?.("[data-llm-provider-kind]");
  if (featured) {
    ev.preventDefault();
    const kind = featured.dataset.llmProviderKind;
    const row =
      providersCache.find(
        (p) => p.scope === "user" && kindMatches(p.kind, kind),
      ) || providersCache.find((p) => kindMatches(p.kind, kind));
    if (row) editProvider(row.id);
    else openFormForKind(kind);
    return;
  }
  const edit = ev.target?.closest?.("[data-llm-provider-edit]");
  if (edit) {
    ev.preventDefault();
    editProvider(edit.dataset.llmProviderEdit);
    return;
  }
  const del = ev.target?.closest?.("[data-llm-provider-delete]");
  if (del) {
    ev.preventDefault();
    const id = del.dataset.llmProviderDelete;
    api("DELETE", `/api/llm/providers/${encodeURIComponent(id)}`)
      .then(() => load())
      .catch((e) => setStatus(e.message, true));
  }
});

document.addEventListener("submit", (ev) => {
  if (ev.target && ev.target.id === FORM_ID) submitForm(ev);
});

window.addEventListener("app-shell-mounted", () => {
  applyKindDefaults();
  load();
});
