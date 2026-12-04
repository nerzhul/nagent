(function () {
  "use strict";

  const LIST_PATH = "/api/blueprints";

  const els = {
    listView: document.getElementById("bp-list-view"),
    editorView: document.getElementById("bp-editor-view"),
    list: document.getElementById("bp-list"),
    status: document.getElementById("bp-status"),
    newBtn: document.getElementById("bp-new"),
    newDialog: document.getElementById("bp-new-dialog"),
    newClose: document.getElementById("bp-new-close"),
    fName: document.getElementById("bp-f-name"),
    fDescription: document.getElementById("bp-f-description"),
    fCreate: document.getElementById("bp-f-create"),
    newError: document.getElementById("bp-new-error"),
    select: document.getElementById("bp-select"),
    back: document.getElementById("bp-back"),
  };

  let tabVisible = window.__nagentMode?.current?.() === "blueprints";
  let blueprints = [];
  let currentName = null;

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

  function setStatus(message, state) {
    if (!els.status) return;
    els.status.textContent = message || "";
    els.status.dataset.state = state || "";
  }

  function setNewError(message) {
    if (!els.newError) return;
    if (!message) {
      els.newError.hidden = true;
      els.newError.textContent = "";
    } else {
      els.newError.hidden = false;
      els.newError.textContent = message;
    }
  }

  function emptyGraph() {
    return { version: 1, nodes: [], edges: [] };
  }

  async function loadList(force) {
    if (!tabVisible && !force) return;
    setStatus("Loading…", "loading");
    try {
      const body = await apiFetch(LIST_PATH);
      blueprints = (body && body.data) || [];
      setStatus("", "");
      renderList();
      renderSelect();
    } catch (err) {
      setStatus(`Could not load blueprints: ${err.message}`, "error");
    }
  }

  function renderSelect() {
    if (!els.select) return;
    els.select.textContent = "";
    for (const bp of blueprints) {
      const opt = document.createElement("option");
      opt.value = bp.name;
      opt.textContent = bp.name;
      if (bp.name === currentName) opt.selected = true;
      els.select.appendChild(opt);
    }
    if (els.select.__comboApi) els.select.__comboApi.refresh();
  }

  function nodeCount(bp) {
    const g = bp && bp.graph;
    return Array.isArray(g && g.nodes) ? g.nodes.length : 0;
  }

  function renderList() {
    if (!els.list) return;
    els.list.textContent = "";
    if (blueprints.length === 0) {
      const li = document.createElement("li");
      li.className = "tasks-empty";
      const text = document.createElement("p");
      text.textContent = "No blueprint yet.";
      const hint = document.createElement("p");
      hint.className = "tasks-empty-hint";
      hint.textContent = "Create a blueprint, compose its node graph in the editor, then reference it from a task.";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "primary";
      btn.textContent = "+ New blueprint";
      btn.addEventListener("click", openNewDialog);
      li.append(text, hint, btn);
      els.list.appendChild(li);
      return;
    }
    for (const bp of blueprints) {
      const li = document.createElement("li");
      li.className = "tasks-item";

      const main = document.createElement("div");
      main.className = "tasks-item-main";
      const name = document.createElement("code");
      name.className = "tasks-item-name";
      name.textContent = bp.name;
      main.appendChild(name);
      const desc = document.createElement("span");
      desc.className = "tasks-item-desc";
      desc.textContent = bp.description || `${nodeCount(bp)} node(s)`;
      main.appendChild(desc);

      const actions = document.createElement("div");
      actions.className = "tasks-item-actions";
      const openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "primary";
      openBtn.textContent = "Edit";
      openBtn.addEventListener("click", () => openEditor(bp.name));
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "ghost tasks-run";
      runBtn.textContent = "Run";
      runBtn.title = "Open this blueprint in run mode";
      runBtn.addEventListener("click", () => openRun(bp.name));
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "ghost danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", () => deleteBlueprint(bp));
      actions.appendChild(openBtn);
      actions.appendChild(runBtn);
      actions.appendChild(delBtn);

      li.appendChild(main);
      li.appendChild(actions);
      els.list.appendChild(li);
    }
  }

  function openNewDialog() {
    setNewError("");
    if (els.fName) els.fName.value = "";
    if (els.fDescription) els.fDescription.value = "";
    if (els.newDialog) els.newDialog.hidden = false;
    if (els.fName) els.fName.focus();
  }

  function closeNewDialog() {
    if (els.newDialog) els.newDialog.hidden = true;
    setNewError("");
  }

  async function createBlueprint() {
    setNewError("");
    const name = (els.fName.value || "").trim().toLowerCase();
    const description = (els.fDescription.value || "").trim();
    try {
      const created = await apiFetch(LIST_PATH, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name, description, graph: emptyGraph() }),
      });
      closeNewDialog();
      await loadList(true);
      document.dispatchEvent(new CustomEvent("blueprints-changed"));
      setStatus(`Blueprint ${created.name} created.`, "ok");
      openEditor(created.name);
    } catch (err) {
      setNewError(err.status === 409
        ? `A blueprint named ${name} already exists — pick another name.`
        : `Could not create: ${err.message}`);
    }
  }

  async function deleteBlueprint(bp) {
    const ok = window.nagentConfirm
      ? await window.nagentConfirm(`Delete the blueprint ${bp.name}? Tasks referencing it keep their name but will fail to resolve.`, { confirmLabel: "Delete" })
      : window.confirm(`Delete the blueprint ${bp.name}?`);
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
    if (els.editorView) els.editorView.hidden = true;
    if (els.listView) els.listView.hidden = false;
    if (window.__nagentBlueprintRun?.close) window.__nagentBlueprintRun.close();
    if (window.__nagentBlueprintEditor?.unload) window.__nagentBlueprintEditor.unload();
    loadList(true);
  }

  async function openEditor(name) {
    switchToBlueprintsTab();
    let bp = blueprints.find((b) => b.name === name);
    if (!bp) {
      try {
        bp = await apiFetch(`${LIST_PATH}/${encodeURIComponent(name)}`);
      } catch (err) {
        setStatus(`Could not open ${name}: ${err.message}`, "error");
        return;
      }
    }
    currentName = bp.name;
    if (els.listView) els.listView.hidden = true;
    if (els.editorView) els.editorView.hidden = false;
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

  if (els.newBtn) els.newBtn.addEventListener("click", openNewDialog);
  if (els.newClose) els.newClose.addEventListener("click", closeNewDialog);
  if (els.fCreate) els.fCreate.addEventListener("click", createBlueprint);
  if (els.back) els.back.addEventListener("click", showList);
  if (els.select) {
    els.select.addEventListener("change", () => {
      if (els.select.value) openEditor(els.select.value);
    });
  }

  document.addEventListener("modechange", (e) => {
    tabVisible = e.detail && e.detail.mode === "blueprints";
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
})();
