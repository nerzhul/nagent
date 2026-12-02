const LIST_ID = "llm-providers-list";
const FORM_ID = "llm-provider-add-form";
const STATUS_ID = "llm-providers-status";

const KIND_BASE_URL = {
  openai: "https://api.openai.com/v1",
  anthropic: "https://api.anthropic.com",
  mistral: "https://api.mistral.ai/v1",
  ollama: "http://localhost:11434",
};

function csrfHeaders() {
  return window.nagentAuth?.csrfHeaders?.() || undefined;
}

function formEls() {
  const form = document.getElementById(FORM_ID);
  if (!form) return null;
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
    submit: form.querySelector("#llm-provider-submit"),
  };
}

function setStatus(msg, isError) {
  const el = document.getElementById(STATUS_ID);
  if (!el) return;
  el.hidden = !msg;
  el.textContent = msg || "";
  el.classList.toggle("error", Boolean(isError));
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

function renderProviders(providers) {
  const list = document.getElementById(LIST_ID);
  if (!list) return;
  list.innerHTML = "";
  for (const p of providers) {
    const li = document.createElement("li");
    li.className = "llm-provider-row";
    const badge = document.createElement("span");
    badge.className = `llm-provider-scope llm-provider-scope--${p.scope}`;
    badge.textContent = p.scope;
    const name = document.createElement("strong");
    name.textContent = p.id;
    const meta = document.createElement("span");
    meta.className = "llm-provider-meta";
    meta.textContent = ` ${p.kind} · ${p.default_model} · ${visibleModelsLabel(p.visible_models)} · ${p.has_api_key ? "key saved" : "no key"}`;
    li.appendChild(badge);
    li.appendChild(name);
    li.appendChild(meta);
    if (p.scope === "user") {
      const del = document.createElement("button");
      del.type = "button";
      del.className = "ghost danger";
      del.textContent = "Delete";
      del.dataset.llmProviderDelete = p.id;
      li.appendChild(del);
    }
    list.appendChild(li);
  }
}

async function load() {
  try {
    const data = await api("GET", "/api/llm/providers");
    renderProviders(data.providers || []);
    setStatus("");
  } catch (e) {
    const list = document.getElementById(LIST_ID);
    if (list) {
      list.innerHTML = "";
      const li = document.createElement("li");
      li.className = "chat-integrations-empty";
      li.textContent = `Could not load providers: ${e.message}`;
      list.appendChild(li);
    }
    setStatus(`Could not load providers: ${e.message}`, true);
  }
}

function applyKindDefaults() {
  const els = formEls();
  if (!els) return;
  const kind = els.kind.value;
  const known = KIND_BASE_URL[kind];
  if (kind === "ollama") {
    els.baseUrl.readOnly = false;
    els.baseUrl.value = els.baseUrl.value || known;
    els.baseUrl.placeholder = "http://localhost:11434";
  } else {
    els.baseUrl.readOnly = true;
    els.baseUrl.value = known;
  }
}

function fillModelChoices(models, selected) {
  const els = formEls();
  if (!els) return;
  els.model.innerHTML = "";
  if (!models.length) {
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "(upstream returned no models)";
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

  els.visibleList.innerHTML = "";
  for (const m of models) {
    const label = document.createElement("label");
    label.className = "llm-provider-visible-item";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.value = m;
    cb.checked = true;
    label.appendChild(cb);
    label.appendChild(document.createTextNode(m));
    els.visibleList.appendChild(label);
  }
  els.visibleField.disabled = models.length === 0;
}

async function listModels() {
  const els = formEls();
  if (!els) return;
  setStatus("Fetching models…");
  els.listBtn.disabled = true;
  try {
    const data = await api("POST", "/api/llm/providers/probe-models", {
      kind: els.kind.value,
      base_url: els.baseUrl.value.trim(),
      api_key: els.apiKey.value || undefined,
    });
    fillModelChoices(data.models || [], els.model.dataset.saved || "");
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

async function submitForm(ev) {
  ev.preventDefault();
  const els = formEls();
  if (!els) return;
  const editing = els.form.dataset.editing || null;
  const model = els.model.value;
  if (!model) {
    setStatus("Pick a default model first (List models).", true);
    return;
  }
  const body = {
    name: els.name.value.trim(),
    kind: els.kind.value,
    base_url: els.baseUrl.value.trim(),
    default_model: model,
    visible_models: collectVisibleModels(),
  };
  if (els.apiKey.value) body.api_key = els.apiKey.value;
  try {
    if (editing) {
      await api("PATCH", `/api/llm/providers/${encodeURIComponent(editing)}`, body);
    } else {
      await api("POST", "/api/llm/providers", body);
    }
    els.form.reset();
    delete els.form.dataset.editing;
    els.name.disabled = false;
    applyKindDefaults();
    fillModelChoices([], "");
    setStatus(editing ? `Updated ${editing}.` : `Added ${body.name}.`);
    await load();
  } catch (e) {
    setStatus(e.message, true);
  }
}

document.addEventListener("change", (ev) => {
  if (ev.target && ev.target.id === "llm-provider-kind") applyKindDefaults();
});

document.addEventListener("click", (ev) => {
  const btn = ev.target?.closest?.("#llm-provider-list-models");
  if (btn) {
    ev.preventDefault();
    listModels();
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
