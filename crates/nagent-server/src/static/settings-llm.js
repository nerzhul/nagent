import { reactive, computed, nextTick, ref, onMounted, onBeforeUnmount } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi } from "/static/vue-support.js";
import { Field } from "/static/vue-components.js";
import { openDrawerRoot, closeDrawerRoot } from "/static/drawer.js";
import { nagentFeatures, subscribeFeatures } from "/static/chat/features.js";
import {
  currentFlags,
  defaults as preferenceDefaults,
  getSubtaskModel,
  getSystem,
  getTemperature,
  loadFromServer,
  saveToServer,
} from "/static/preferences.js";

const llmDefaults = reactive({
  system: getSystem() || "",
  temperature:
    getTemperature() != null ? String(getTemperature()) : String(preferenceDefaults().temperature),
  subtaskModel: getSubtaskModel(),
});

export const llmDefaultsApi = {
  set(system, temperature, subtaskModel) {
    if (typeof system === "string") llmDefaults.system = system;
    if (typeof temperature === "string" || typeof temperature === "number") {
      llmDefaults.temperature = String(temperature);
    }
    if (typeof subtaskModel === "string") llmDefaults.subtaskModel = subtaskModel;
  },
  hydrate(system, temperature) {
    if (system && !llmDefaults.system) llmDefaults.system = system;
    if (temperature != null && !llmDefaults.temperature) {
      llmDefaults.temperature = String(temperature);
    }
  },
};

function persistLlmDefaults() {
  const f = currentFlags();
  const raw = llmDefaults.temperature.trim();
  const n = Number.parseFloat(raw);
  saveToServer(
    f.location,
    f.timezone,
    f.reply_language,
    llmDefaults.system.trim() || null,
    raw !== "" && Number.isFinite(n) ? n : null,
    f.memory_enabled,
    llmDefaults.subtaskModel.trim() || null,
  );
}

const LlmDefaultsForm = {
  components: { Field },
  setup() {
    const subtaskGroups = ref(
      Array.isArray(nagentFeatures?.llm_model_groups) ? nagentFeatures.llm_model_groups : [],
    );
    let unsubscribe = null;
    const refreshGroups = () => {
      subtaskGroups.value = Array.isArray(nagentFeatures?.llm_model_groups)
        ? nagentFeatures.llm_model_groups
        : [];
    };
    onMounted(() => {
      refreshGroups();
      unsubscribe = subscribeFeatures(refreshGroups);
    });
    onBeforeUnmount(() => {
      if (unsubscribe) unsubscribe();
    });
    loadFromServer().then((p) => {
      if (p) {
        llmDefaultsApi.hydrate(p.additional_instructions, p.temperature);
        if (p.subtask_model && !llmDefaults.subtaskModel) {
          llmDefaults.subtaskModel = p.subtask_model;
        }
      }
    });
    function onInput() {
      persistLlmDefaults();
    }
    function onReset() {
      llmDefaults.system = preferenceDefaults().system;
      llmDefaults.temperature = String(preferenceDefaults().temperature);
      llmDefaults.subtaskModel = "";
      const f = currentFlags();
      saveToServer(
        f.location,
        f.timezone,
        f.reply_language,
        null,
        preferenceDefaults().temperature,
        f.memory_enabled,
        null,
      );
    }
    return {
      system: computed({
        get: () => llmDefaults.system,
        set: (v) => { llmDefaults.system = v; },
      }),
      temperature: computed({
        get: () => llmDefaults.temperature,
        set: (v) => { llmDefaults.temperature = v; },
      }),
      subtaskModel: computed({
        get: () => llmDefaults.subtaskModel,
        set: (v) => { llmDefaults.subtaskModel = v; },
      }),
      subtaskGroups,
      onInput,
      onReset,
    };
  },
};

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

const apiClient = useApi();

function api(method, uri, body) {
  return apiClient.request(uri, { method, body });
}

const state = reactive({
  providers: [],
  loadError: "",
  pageStatus: "",
  pageStatusError: false,
  form: { name: "", kind: "openai", base_url: "", api_key: "", enabled: true, model: "" },
  editing: null,
  visibleRaw: '"all"',
  savedModel: "",
  submitLabel: "Add provider",
  formHidden: true,
  modelChoices: [],
  filterQuery: "",
  visibleSelection: [],
  nameDisabled: false,
  kindDisabled: false,
  baseUrlReadOnly: true,
  baseUrlDisabled: false,
  baseUrlPlaceholder: "https://…",
  apiKeyDisabled: false,
  apiKeyPlaceholder: "API key (stored encrypted)",
  listBtnDisabled: false,
  modelDisabled: true,
  visibleFieldDisabled: true,
  drawerStatus: "",
  drawerStatusError: false,
});

const customRows = computed(() =>
  state.providers.filter((p) => p.scope === "user" && !FEATURED_KINDS.includes(p.kind)),
);

const filteredModels = computed(() => {
  const q = state.filterQuery.trim().toLowerCase();
  return q
    ? state.modelChoices.filter((m) => m.toLowerCase().includes(q))
    : state.modelChoices;
});

const canSubmit = computed(() => state.editing === "internal" || Boolean(state.form.model));

function kindDefaults(kind) {
  return CATALOG.find((c) => c.id === kind) || null;
}

function parseVisible(raw) {
  try {
    const v = JSON.parse(raw);
    if (v === "all") return null;
    if (Array.isArray(v)) return v;
  } catch (_) {   }
  return null;
}

function visibleModelsLabel(raw) {
  try {
    const v = JSON.parse(raw);
    if (v === "all") return "all models";
    if (Array.isArray(v)) return v.length === 0 ? "no models" : `${v.length} selected`;
  } catch (_) {   }
  return raw;
}

function kindMatches(rowKind, catalogId) {
  return rowKind.replace(/-/g, "_") === catalogId;
}

function featuredRow(kind) {
  return (
    state.providers.find((p) => p.scope === "user" && kindMatches(p.kind, kind)) ||
    state.providers.find((p) => kindMatches(p.kind, kind))
  );
}

function featuredStatus(kind) {
  const row = featuredRow(kind);
  if (!row) return "Not configured";
  if (row.scope === "user") {
    const userRows = state.providers.filter((p) => p.scope === "user" && kindMatches(p.kind, kind));
    return [
      row.has_api_key ? "key saved" : "no key",
      row.enabled ? "" : "disabled",
      userRows.length > 1 ? `+${userRows.length - 1} more` : "",
    ].filter(Boolean).join(" · ");
  }
  return "managed by the operator";
}

function customStatus(p) {
  return [
    p.base_url,
    p.default_model,
    visibleModelsLabel(p.visible_models),
    p.has_api_key ? "key saved" : "no key",
    p.enabled ? "" : "disabled",
  ].filter(Boolean).join(" · ");
}

function setStatus(msg, isError) {
  const inDrawer = Boolean(drawerState) && editorHost?.isConnected;
  if (inDrawer) {
    state.drawerStatus = msg || "";
    state.drawerStatusError = Boolean(isError);
  } else {
    state.pageStatus = msg || "";
    state.pageStatusError = Boolean(isError);
  }
}

let editorHost = null;
let drawerState = null;

function openProviderDrawer(title, subtitle) {
  closeProviderDrawer();
  editorHost = document.getElementById("llm-provider-editor") || editorHost;
  if (!editorHost) return null;
  const previouslyFocused = document.activeElement;
  const overlay = document.createElement("div");
  overlay.className = "drawer";
  overlay.hidden = true;
  overlay.dataset.open = "false";
  const scrim = document.createElement("button");
  scrim.type = "button";
  scrim.className = "drawer__scrim";
  scrim.tabIndex = -1;
  scrim.setAttribute("aria-label", "Close");
  scrim.addEventListener("click", () => close());
  const drawer = document.createElement("aside");
  drawer.className = "drawer__panel";
  drawer.setAttribute("role", "dialog");
  drawer.setAttribute("aria-modal", "true");
  drawer.setAttribute("aria-label", title);

  let closed = false;
  const finishClose = () => {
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
    setStatus("");
    closeDrawerRoot(overlay, { remove: true, onClosed: finishClose });
  };
  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  drawerState = { close };

  const head = document.createElement("header");
  head.className = "drawer__head";
  const headMain = document.createElement("div");
  const titleEl = document.createElement("h2");
  titleEl.className = "drawer__title";
  titleEl.textContent = title;
  const subtitleEl = document.createElement("p");
  subtitleEl.className = "drawer__subtitle";
  subtitleEl.textContent = subtitle;
  headMain.append(titleEl, subtitleEl);
  const closeBtn = document.createElement("button");
  closeBtn.type = "button";
  closeBtn.className = "drawer__close";
  closeBtn.setAttribute("aria-label", "Close");
  closeBtn.textContent = "×";
  closeBtn.addEventListener("click", close);
  head.append(headMain, closeBtn);
  drawer.appendChild(head);

  const body = document.createElement("div");
  body.className = "drawer__body";
  editorHost.hidden = false;
  body.appendChild(editorHost);
  drawer.appendChild(body);

  overlay.appendChild(scrim);
  overlay.appendChild(drawer);
  document.body.appendChild(overlay);
  document.addEventListener("keydown", onKeydown, true);
  openDrawerRoot(overlay);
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

function applyKindDefaults() {
  const kind = state.form.kind;
  const known = kindDefaults(kind);
  if (EDITABLE_BASE_URL_KINDS.includes(kind)) {
    state.baseUrlReadOnly = false;
    state.baseUrlDisabled = false;
    state.form.base_url = "";
    state.baseUrlPlaceholder = kind === "ollama" ? "http://localhost:11434" : "https://your-endpoint/v1";
  } else {
    state.baseUrlReadOnly = true;
    state.form.base_url = known ? known.base_url : "";
    state.baseUrlPlaceholder = "https://…";
  }
}

function fillModelChoices(models, selected, visibleRaw) {
  state.modelChoices = models;
  state.filterQuery = "";
  const visible = parseVisible(visibleRaw);
  state.visibleSelection = visible === null ? [...models] : models.filter((m) => visible.includes(m));
  state.form.model = selected && models.includes(selected) ? selected : models[0] || "";
  state.modelDisabled = models.length === 0;
  state.visibleFieldDisabled = models.length === 0;
  nextTick(() => {
    document.getElementById("llm-provider-model")?.__comboApi?.refresh?.();
  });
}

function resetForm() {
  state.form = { name: "", kind: "openai", base_url: "", api_key: "", enabled: true, model: "" };
  state.editing = null;
  state.visibleRaw = '"all"';
  state.savedModel = "";
  state.submitLabel = "Add provider";
  state.nameDisabled = false;
  state.kindDisabled = false;
  state.baseUrlDisabled = false;
  state.baseUrlReadOnly = true;
  state.apiKeyDisabled = false;
  state.apiKeyPlaceholder = "API key (stored encrypted)";
  state.listBtnDisabled = false;
  applyKindDefaults();
  fillModelChoices([], "", '"all"');
}

async function load() {
  try {
    const data = await api("GET", "/api/llm/providers");
    state.providers = data.providers || [];
    state.loadError = "";
    setStatus("");
  } catch (e) {
    state.loadError = e.message;
    setStatus(`Could not load providers: ${e.message}`, true);
  }
}

function openFormForKind(kind) {
  const entry = kindDefaults(kind);
  openProviderDrawer(
    kind === "internal" ? "Internal provider" : `Add ${entry ? entry.label : kind}`,
    drawerCatalogSubtitle(kind),
  );
  resetForm();
  state.formHidden = false;
  state.form.kind = kind;
  applyKindDefaults();
  nextTick(() => document.getElementById("llm-provider-api-key")?.focus());
}

async function editProvider(id) {
  const p = state.providers.find((x) => x.id === id);
  if (!p) return;
  openProviderDrawer(
    p.scope === "internal" ? "Internal provider" : `Edit ${p.id}`,
    drawerCatalogSubtitle(p.kind),
  );
  state.editing = p.id;
  state.visibleRaw = p.visible_models;
  state.form.enabled = p.enabled;
  state.submitLabel = "Save changes";
  state.formHidden = false;
  if (p.scope === "internal") {
    state.form.name = p.id;
    state.form.kind = p.kind;
    state.nameDisabled = true;
    state.kindDisabled = true;
    state.form.base_url = p.base_url;
    state.baseUrlDisabled = true;
    state.form.api_key = "";
    state.apiKeyDisabled = true;
    state.apiKeyPlaceholder = "managed by the server operator";
    state.listBtnDisabled = true;
    setStatus("Fetching internal models…");
    try {
      const data = await api("GET", "/api/llm/providers/internal/models");
      fillModelChoices(data.models || [], p.default_model, p.visible_models);
      state.modelDisabled = true;
      setStatus("");
    } catch (e) {
      setStatus(e.message, true);
    }
    return;
  }
  state.form.name = p.id;
  state.nameDisabled = false;
  state.form.kind = p.kind;
  state.baseUrlReadOnly = !EDITABLE_BASE_URL_KINDS.includes(p.kind);
  state.form.base_url = p.base_url;
  state.form.api_key = "";
  state.apiKeyPlaceholder = p.has_api_key ? "API key (saved — leave empty to keep)" : "API key (stored encrypted)";
  state.savedModel = p.default_model;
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

async function listModels() {
  setStatus("Fetching models…");
  state.listBtnDisabled = true;
  try {
    const editing = state.editing;
    let data;
    if (editing && editing !== "internal" && !state.form.api_key) {
      data = await api("GET", `/api/llm/providers/${encodeURIComponent(editing)}/models`);
    } else {
      data = await api("POST", "/api/llm/providers/probe-models", {
        kind: state.form.kind,
        base_url: state.form.base_url.trim(),
        api_key: state.form.api_key || undefined,
      });
    }
    fillModelChoices(data.models || [], state.savedModel || "", state.visibleRaw || '"all"');
    setStatus(data.models?.length ? `${data.models.length} models loaded.` : "Upstream returned no models.");
  } catch (e) {
    setStatus(e.message, true);
  } finally {
    state.listBtnDisabled = false;
  }
}

function collectVisibleModels() {
  if (state.visibleFieldDisabled) return "all";
  if (state.visibleSelection.length === state.modelChoices.length) return "all";
  return state.visibleSelection;
}

async function onSubmit() {
  const editing = state.editing;
  let body;
  if (editing === "internal") {
    body = {
      visible_models: collectVisibleModels(),
      enabled: state.form.enabled,
    };
  } else {
    const model = state.form.model;
    if (!model) {
      setStatus("Pick a default model first (List models).", true);
      return;
    }
    body = {
      name: state.form.name.trim(),
      kind: state.form.kind,
      base_url: state.form.base_url.trim(),
      default_model: model,
      visible_models: collectVisibleModels(),
      enabled: state.form.enabled,
    };
    if (state.form.api_key) body.api_key = state.form.api_key;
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

function onFeatured(kind) {
  const row = featuredRow(kind);
  if (row) editProvider(row.id);
  else openFormForKind(kind);
}

function onAddCustom() {
  openFormForKind("openai_compatible");
}

function onEdit(id) {
  editProvider(id);
}

async function onDelete(id) {
  try {
    await api("DELETE", `/api/llm/providers/${encodeURIComponent(id)}`);
    await load();
  } catch (e) {
    setStatus(e.message, true);
  }
}

const ProvidersLists = {
  setup() {
    return {
      catalog: CATALOG,
      loadError: computed(() => state.loadError),
      providers: computed(() => state.providers),
      customRows,
      pageStatus: computed(() => state.pageStatus),
      pageStatusError: computed(() => state.pageStatusError),
      featuredRow,
      featuredStatus,
      customStatus,
      onFeatured,
      onAddCustom,
      onEdit,
      onDelete,
    };
  },
};

const ProviderForm = {
  setup() {
    return {
      form: computed({
        get: () => state.form,
        set: (v) => { state.form = v; },
      }),
      formHidden: computed(() => state.formHidden),
      nameDisabled: computed(() => state.nameDisabled),
      kindDisabled: computed(() => state.kindDisabled),
      baseUrlReadOnly: computed(() => state.baseUrlReadOnly),
      baseUrlDisabled: computed(() => state.baseUrlDisabled),
      baseUrlPlaceholder: computed(() => state.baseUrlPlaceholder),
      apiKeyDisabled: computed(() => state.apiKeyDisabled),
      apiKeyPlaceholder: computed(() => state.apiKeyPlaceholder),
      listBtnDisabled: computed(() => state.listBtnDisabled),
      modelDisabled: computed(() => state.modelDisabled),
      visibleFieldDisabled: computed(() => state.visibleFieldDisabled),
      modelChoices: computed(() => state.modelChoices),
      filteredModels,
      filterQuery: computed({
        get: () => state.filterQuery,
        set: (v) => { state.filterQuery = v; },
      }),
      visibleSelection: computed({
        get: () => state.visibleSelection,
        set: (v) => { state.visibleSelection = v; },
      }),
      canSubmit,
      submitLabel: computed(() => state.submitLabel),
      drawerStatus: computed(() => state.drawerStatus),
      drawerStatusError: computed(() => state.drawerStatusError),
      applyKindDefaults,
      listModels,
      onSubmit,
      closeDrawer: closeProviderDrawer,
    };
  },
};

const LlmReasoningInfoBlock = {
  setup() {
    const info = ref(nagentFeatures.llm_reasoning || null);
    let unsubscribe = null;
    const update = () => {
      info.value = nagentFeatures.llm_reasoning || null;
    };
    onMounted(() => {
      update();
      unsubscribe = subscribeFeatures(update);
    });
    onBeforeUnmount(() => {
      if (unsubscribe) unsubscribe();
    });
    return { info };
  },
};

function mountLlmSettings() {
  mountApp("#settings-llm .llm-providers-block", ProvidersLists);
  mountApp("#llm-provider-editor", ProviderForm);
  mountApp("#settings-llm .settings-llm-defaults", LlmDefaultsForm);
  mountApp("#settings-llm-reasoning", LlmReasoningInfoBlock);
  load();
}

window.addEventListener("app-shell-mounted", mountLlmSettings);
mountLlmSettings();
