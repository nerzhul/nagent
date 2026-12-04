import { reactive, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const LIST_PATH = "/api/blueprints";

function csrfHeaders() {
  return window.nagentAuth?.csrfHeaders?.() || {};
}

async function apiFetch(path, options) {
  const resp = await fetch(path, {
    credentials: "same-origin",
    ...(options || {}),
    headers: { ...(csrfHeaders() || {}), ...((options || {}).headers || {}) },
  });
  if (!resp.ok) {
    let msg = `HTTP ${resp.status}`;
    try {
      const body = await resp.json();
      if (body && typeof body.error === "string") msg = body.error;
    } catch (_e) { /* keep the status */ }
    const err = new Error(msg);
    err.status = resp.status;
    throw err;
  }
  if (resp.status === 204) return null;
  const text = await resp.text();
  return text ? JSON.parse(text) : null;
}

const BlueprintsView = {
  setup() {
    let tabVisible = window.__nagentMode?.current?.() === "blueprints";
    const blueprints = ref([]);
    const statusText = ref("");
    const statusState = ref("");
    const newDialogOpen = ref(false);
    const newError = ref("");
    const newForm = reactive({ name: "", description: "" });
    let currentName = null;

    function setStatus(message, state) {
      statusText.value = message || "";
      statusState.value = state || "";
    }

    function nodeCount(bp) {
      const g = bp && bp.graph;
      return Array.isArray(g && g.nodes) ? g.nodes.length : 0;
    }

    function renderSelect() {
      const select = document.getElementById("bp-select");
      if (!select) return;
      select.textContent = "";
      for (const bp of blueprints.value) {
        const opt = document.createElement("option");
        opt.value = bp.name;
        opt.textContent = bp.name;
        if (bp.name === currentName) opt.selected = true;
        select.appendChild(opt);
      }
      if (select.__comboApi) select.__comboApi.refresh();
    }

    async function loadList(force) {
      if (!tabVisible && !force) return;
      setStatus("Loading…", "loading");
      try {
        const body = await apiFetch(LIST_PATH);
        blueprints.value = (body && body.data) || [];
        setStatus("", "");
        renderSelect();
      } catch (err) {
        setStatus(`Could not load blueprints: ${err.message}`, "error");
      }
    }

    function openNewDialog() {
      newError.value = "";
      newForm.name = "";
      newForm.description = "";
      newDialogOpen.value = true;
      requestAnimationFrame(() => document.getElementById("bp-f-name")?.focus());
    }

    function closeNewDialog() {
      newDialogOpen.value = false;
      newError.value = "";
    }

    async function createBlueprint() {
      newError.value = "";
      const name = (newForm.name || "").trim().toLowerCase();
      const description = (newForm.description || "").trim();
      try {
        const created = await apiFetch(LIST_PATH, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ name, description, graph: { version: 1, nodes: [], edges: [] } }),
        });
        closeNewDialog();
        await loadList(true);
        document.dispatchEvent(new CustomEvent("blueprints-changed"));
        setStatus(`Blueprint ${created.name} created.`, "ok");
        openEditor(created.name);
      } catch (err) {
        newError.value = err.status === 409
          ? `A blueprint named ${name} already exists — pick another name.`
          : `Could not create: ${err.message}`;
      }
    }

    async function deleteBlueprint(bp) {
      const ok = await window.nagentConfirm(`Delete the blueprint ${bp.name}? Tasks referencing it keep their name but will fail to resolve.`, { confirmLabel: "Delete" });
      if (!ok) return;
      try {
        await apiFetch(`${LIST_PATH}/${encodeURIComponent(bp.name)}`, { method: "DELETE" });
        await loadList(true);
        document.dispatchEvent(new CustomEvent("blueprints-changed"));
        setStatus(`Deleted ${bp.name}.`, "ok");
      } catch (err) {
        setStatus(`Could not delete: ${err.message}`, "error");
      }
    }

    function switchToBlueprintsTab() {
      const btn = document.getElementById("mode-blueprints-btn");
      if (btn && window.__nagentMode?.current?.() !== "blueprints") btn.click();
    }

    function showList() {
      currentName = null;
      const editorView = document.getElementById("bp-editor-view");
      const listView = document.getElementById("bp-list-view");
      if (editorView) editorView.hidden = true;
      if (listView) listView.hidden = false;
      if (window.__nagentBlueprintRun?.close) window.__nagentBlueprintRun.close();
      if (window.__nagentBlueprintEditor?.unload) window.__nagentBlueprintEditor.unload();
      loadList(true);
    }

    async function openEditor(name) {
      switchToBlueprintsTab();
      let bp = blueprints.value.find((b) => b.name === name);
      if (!bp) {
        try {
          bp = await apiFetch(`${LIST_PATH}/${encodeURIComponent(name)}`);
        } catch (err) {
          setStatus(`Could not open ${name}: ${err.message}`, "error");
          return;
        }
      }
      currentName = bp.name;
      const listView = document.getElementById("bp-list-view");
      const editorView = document.getElementById("bp-editor-view");
      if (listView) listView.hidden = true;
      if (editorView) editorView.hidden = false;
      renderSelect();
      if (window.__nagentBlueprintEditor?.load) {
        window.__nagentBlueprintEditor.load(bp);
      }
    }

    async function openRun(name, opts) {
      await openEditor(name);
      if (window.__nagentBlueprintRun?.start) {
        window.__nagentBlueprintRun.start(name, opts);
      }
    }

    document.addEventListener("modechange", (e) => {
      tabVisible = !!(e.detail && e.detail.mode === "blueprints");
      if (tabVisible && !currentName) loadList(true);
    });

    if (tabVisible && !currentName) loadList(true);

    globalThis.__nagentBlueprints = {
      list: () => apiFetch(LIST_PATH).then((body) => (body && body.data) || []),
      refresh: loadList,
      openEditor,
      openRun,
      showList,
      apiFetch,
    };

    return {
      blueprints, statusText, statusState, newDialogOpen, newError, newForm,
      nodeCount, loadList, openNewDialog, closeNewDialog, createBlueprint,
      deleteBlueprint, openEditor, openRun,
    };
  },
};

function mountBlueprintsView() {
  mountApp("#bp-list-view", BlueprintsView);
  const back = document.getElementById("bp-back");
  const select = document.getElementById("bp-select");
  if (back && !back.__bpWired) {
    back.__bpWired = true;
    back.addEventListener("click", () => globalThis.__nagentBlueprints?.showList?.());
  }
  if (select && !select.__bpWired) {
    select.__bpWired = true;
    select.addEventListener("change", () => {
      if (select.value) globalThis.__nagentBlueprints?.openEditor?.(select.value);
    });
  }
}

window.addEventListener("app-shell-mounted", mountBlueprintsView);
mountBlueprintsView();
