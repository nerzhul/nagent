import { reactive, ref, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi } from "/static/vue-support.js";
import { PageHeader } from "/static/vue-components.js";
import { blueprintRun } from "/static/blueprint-run.js";
import { blueprintEditor } from "/static/blueprint-editor.js";
import { mode } from "/static/mode.js";

const LIST_PATH = "/api/blueprints";

const api = useApi();

const apiFetch = (path, options) => api.request(path, options);

let impl = null;

export const blueprintsView = {
  list: () => impl?.list(),
  refresh: () => impl?.refresh(),
  openEditor: (name) => impl?.openEditor(name),
  openRun: (name, opts) => impl?.openRun(name, opts),
  showList: () => impl?.showList(),
  apiFetch: (path, options) => impl?.apiFetch(path, options),
};

const BlueprintsView = {
  components: { PageHeader },
  setup() {
    let tabVisible = mode.current() === "blueprints";
    const blueprints = ref([]);
    const templates = ref([]);
    const statusText = ref("");
    const statusState = ref("");
    const newDialogOpen = ref(false);
    const newError = ref("");
    const newForm = reactive({ name: "", description: "" });
    let currentName = null;
    let templatesLoaded = false;

    const TEMPLATES_PATH = "/api/blueprints/templates";

    async function loadTemplates() {
      if (templatesLoaded) return;
      templatesLoaded = true;
      try {
        const body = await api.get(TEMPLATES_PATH);
        templates.value = (body && body.data) || [];
      } catch (err) {
        templatesLoaded = false;
        templates.value = [];
      }
    }

    async function installTemplate(t) {
      try {
        await api.post(`${TEMPLATES_PATH}/${encodeURIComponent(t.name)}/install`);
        await loadList(true);
        document.dispatchEvent(new CustomEvent("blueprints-changed"));
        setStatus(`Installed ${t.name} — open the Tasks tab to schedule it.`, "ok");
      } catch (err) {
        setStatus(
          err.status === 409
            ? `${t.name} is already installed — edit or duplicate it instead.`
            : `Could not install ${t.name}: ${err.message}`,
          err.status === 409 ? "ok" : "error",
        );
      }
    }

    /// Import-menu item: close the dropdown first (a native <details>
    /// stays open otherwise), then install the template.
    async function pickTemplate(t) {
      const menu = document.getElementById("bp-import-menu");
      if (menu) menu.open = false;
      await installTemplate(t);
    }

    // Close the import dropdown on outside clicks: native <details>
    // has no such behavior and the menu overlays the list.
    document.addEventListener("click", (ev) => {
      const menu = document.getElementById("bp-import-menu");
      if (menu && menu.open && !menu.contains(ev.target)) menu.open = false;
    });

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
        const body = await api.get(LIST_PATH);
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
        const created = await api.post(LIST_PATH, {
          name,
          description,
          graph: { version: 1, nodes: [], edges: [] },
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
        await api.del(`${LIST_PATH}/${encodeURIComponent(bp.name)}`);
        await loadList(true);
        document.dispatchEvent(new CustomEvent("blueprints-changed"));
        setStatus(`Deleted ${bp.name}.`, "ok");
      } catch (err) {
        setStatus(`Could not delete: ${err.message}`, "error");
      }
    }

    function switchToBlueprintsTab() {
      const btn = document.getElementById("mode-blueprints-btn");
      if (btn && mode.current() !== "blueprints") btn.click();
    }

    function showList() {
      currentName = null;
      const editorView = document.getElementById("bp-editor-view");
      const listView = document.getElementById("bp-list-view");
      if (editorView) editorView.hidden = true;
      if (listView) listView.hidden = false;
      blueprintRun.close();
      blueprintEditor.unload();
      loadList(true);
    }

    async function openEditor(name) {
      switchToBlueprintsTab();
      let bp = blueprints.value.find((b) => b.name === name);
      if (!bp) {
        try {
          bp = await api.get(`${LIST_PATH}/${encodeURIComponent(name)}`);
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
      blueprintEditor.load(bp);
    }

    async function openRun(name, opts) {
      await openEditor(name);
      blueprintRun.start(name, opts);
    }

    document.addEventListener("modechange", (e) => {
      tabVisible = !!(e.detail && e.detail.mode === "blueprints");
      if (tabVisible) {
        loadTemplates();
        if (!currentName) loadList(true);
      }
    });

    if (tabVisible) {
      loadTemplates();
      if (!currentName) loadList(true);
    }

    impl = {
      list: () => api.get(LIST_PATH).then((body) => (body && body.data) || []),
      refresh: loadList,
      openEditor,
      openRun,
      showList,
      apiFetch,
    };

    onMounted(() => {
      const exportBtn = document.getElementById("bp-export-btn");
      if (exportBtn && !exportBtn.__bpWired) {
        exportBtn.__bpWired = true;
        exportBtn.addEventListener("click", async () => {
          const name = currentName;
          if (!name) return;
          try {
            const data = await apiFetch(`/api/blueprints/${encodeURIComponent(name)}/export`);
            const blob = new Blob([JSON.stringify(data, null, 2)], { type: "application/json" });
            const url = URL.createObjectURL(blob);
            const a = document.createElement("a");
            a.href = url;
            a.download = `${name}.blueprint.json`;
            a.click();
            URL.revokeObjectURL(url);
            setStatus(`Exported ${name}.`, "ok");
          } catch (err) {
            setStatus(`Export failed: ${err.message}`, "error");
          }
        });
      }
      const importBtn = document.getElementById("bp-import-file-btn");
      const importInput = document.getElementById("bp-import-file-input");
      if (importBtn && importInput && !importBtn.__bpWired) {
        importBtn.__bpWired = true;
        importBtn.addEventListener("click", () => importInput.click());
        importInput.addEventListener("change", async () => {
          const file = importInput.files?.[0];
          if (!file) return;
          importInput.value = "";
          try {
            const text = await file.text();
            const body = JSON.parse(text);
            await apiFetch("/api/blueprints/import", {
              method: "POST",
              body,
            });
            await loadList(true);
            document.dispatchEvent(new CustomEvent("blueprints-changed"));
            setStatus(`Imported ${body.name || file.name}.`, "ok");
          } catch (err) {
            setStatus(
              err.status === 409
                ? "A blueprint with that name already exists — rename the file or delete the existing blueprint."
                : `Import failed: ${err.message}`,
              "error",
            );
          }
        });
      }
    });

    return {
      blueprints, templates, statusText, statusState, newDialogOpen, newError, newForm,
      nodeCount, loadList, openNewDialog, closeNewDialog, createBlueprint,
      deleteBlueprint, openEditor, openRun, installTemplate, pickTemplate,
    };
  },
};

function mountBlueprintsView() {
  mountApp("#bp-list-view", BlueprintsView);
  const back = document.getElementById("bp-back");
  const select = document.getElementById("bp-select");
  if (back && !back.__bpWired) {
    back.__bpWired = true;
    back.addEventListener("click", () => blueprintsView.showList());
  }
  if (select && !select.__bpWired) {
    select.__bpWired = true;
    select.addEventListener("change", () => {
      if (select.value) blueprintsView.openEditor(select.value);
    });
  }
}

window.addEventListener("app-shell-mounted", mountBlueprintsView);
mountBlueprintsView();
