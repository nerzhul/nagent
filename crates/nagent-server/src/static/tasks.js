(function () {
  "use strict";

  const LIST_PATH = "/api/tasks";
  const BLUEPRINTS_PATH = "/api/blueprints";

  const els = {
    list: document.getElementById("tasks-list"),
    status: document.getElementById("tasks-status"),
    refresh: document.getElementById("tasks-refresh"),
    newBtn: document.getElementById("tasks-new"),
    sandbox: document.getElementById("tasks-sandbox"),
    sandboxTitle: document.getElementById("tasks-sandbox-title"),
    sandboxClose: document.getElementById("tasks-sandbox-close"),
    fName: document.getElementById("tasks-f-name"),
    fBlueprint: document.getElementById("tasks-f-blueprint"),
    fSave: document.getElementById("tasks-f-save"),
    sandboxError: document.getElementById("tasks-sandbox-error"),
  };

  let tabVisible = window.__nagentMode?.current?.() === "tasks";
  let tasks = [];
  let blueprints = [];
  let editingName = null;

  function csrfHeaders() {
    return window.nagentAuth?.csrfHeaders?.() || {};
  }

  function setStatus(message, state) {
    if (!els.status) return;
    els.status.textContent = message || "";
    els.status.dataset.state = state || "";
  }

  function setSandboxError(message) {
    if (!els.sandboxError) return;
    if (!message) {
      els.sandboxError.hidden = true;
      els.sandboxError.textContent = "";
    } else {
      els.sandboxError.hidden = false;
      els.sandboxError.textContent = message;
    }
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

  async function loadAll(force) {
    if (!tabVisible && !force) return;
    setStatus("Loading…", "loading");
    try {
      const [tasksBody, bpBody] = await Promise.all([
        apiFetch(LIST_PATH),
        apiFetch(BLUEPRINTS_PATH).catch(() => ({ data: [] })),
      ]);
      tasks = (tasksBody && tasksBody.data) || [];
      blueprints = (bpBody && bpBody.data) || [];
      setStatus("", "");
      renderList();
    } catch (err) {
      setStatus(`Could not load tasks: ${err.message}`, "error");
    }
  }

  function renderList() {
    if (!els.list) return;
    els.list.textContent = "";
    if (tasks.length === 0) {
      const li = document.createElement("li");
      li.className = "tasks-empty";
      const text = document.createElement("p");
      text.textContent = "No task yet.";
      const hint = document.createElement("p");
      hint.className = "tasks-empty-hint";
      hint.textContent = "Create a blueprint in the Blueprints tab first, then attach a task to it. Typing /name in chat opens the blueprint's run view.";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "primary";
      btn.textContent = "+ New task";
      btn.addEventListener("click", () => openSandbox(null));
      li.append(text, hint, btn);
      els.list.appendChild(li);
      return;
    }
    for (const t of tasks) {
      const li = document.createElement("li");
      li.className = "tasks-item";

      const main = document.createElement("div");
      main.className = "tasks-item-main";
      const name = document.createElement("code");
      name.className = "tasks-item-name";
      name.textContent = `/${t.name}`;
      main.appendChild(name);
      const desc = document.createElement("span");
      desc.className = "tasks-item-desc";
      desc.textContent = t.blueprint ? `runs blueprint ${t.blueprint}` : "blueprint missing";
      main.appendChild(desc);

      const actions = document.createElement("div");
      actions.className = "tasks-item-actions";
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "primary tasks-run";
      runBtn.textContent = "Run";
      runBtn.title = "Open the blueprint's run view";
      runBtn.addEventListener("click", () => {
        if (t.blueprint && window.__nagentBlueprints?.openRun) window.__nagentBlueprints.openRun(t.blueprint);
      });
      const editBpBtn = document.createElement("button");
      editBpBtn.type = "button";
      editBpBtn.className = "ghost";
      editBpBtn.textContent = "Edit blueprint";
      editBpBtn.addEventListener("click", () => {
        if (t.blueprint && window.__nagentBlueprints?.openEditor) window.__nagentBlueprints.openEditor(t.blueprint);
      });
      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "ghost";
      editBtn.textContent = "Edit";
      editBtn.addEventListener("click", () => openSandbox(t));
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "ghost danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", () => deleteTask(t));
      actions.appendChild(runBtn);
      actions.appendChild(editBpBtn);
      actions.appendChild(editBtn);
      actions.appendChild(delBtn);

      li.appendChild(main);
      li.appendChild(actions);
      els.list.appendChild(li);
    }
  }

  function fillBlueprintSelect(selected) {
    if (!els.fBlueprint) return;
    els.fBlueprint.textContent = "";
    if (blueprints.length === 0) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = "(no blueprint yet — create one in the Blueprints tab)";
      els.fBlueprint.appendChild(opt);
      return;
    }
    for (const bp of blueprints) {
      const opt = document.createElement("option");
      opt.value = bp.name;
      opt.textContent = bp.name;
      if (bp.name === selected) opt.selected = true;
      els.fBlueprint.appendChild(opt);
    }
    if (els.fBlueprint.__comboApi) els.fBlueprint.__comboApi.refresh();
  }

  function openSandbox(t) {
    editingName = t ? t.name : null;
    if (els.sandboxTitle) {
      els.sandboxTitle.textContent = t ? `Edit /${t.name}` : "New task";
    }
    if (els.fName) {
      els.fName.value = t ? t.name : "";
      els.fName.disabled = false;
    }
    fillBlueprintSelect(t ? t.blueprint : (blueprints[0] && blueprints[0].name));
    setSandboxError("");
    if (els.sandbox) els.sandbox.hidden = false;
    if (els.fName) els.fName.focus();
  }

  function closeSandbox() {
    editingName = null;
    if (els.sandbox) els.sandbox.hidden = true;
    setSandboxError("");
  }

  async function saveTask() {
    setSandboxError("");
    const name = (els.fName.value || "").trim().toLowerCase();
    const blueprint = els.fBlueprint ? els.fBlueprint.value : "";
    if (!name) {
      setSandboxError("Pick a name for the /name command.");
      return;
    }
    if (!blueprint) {
      setSandboxError("Pick a blueprint — create one in the Blueprints tab first.");
      return;
    }
    const body = { name, blueprint };
    try {
      if (editingName) {
        await apiFetch(`${LIST_PATH}/${encodeURIComponent(editingName)}`, {
          method: "PUT",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
        });
      } else {
        await apiFetch(LIST_PATH, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
        });
      }
      closeSandbox();
      await loadAll();
      document.dispatchEvent(new CustomEvent("tasks-changed"));
      setStatus(editingName ? "Task updated." : "Task saved.", "ok");
    } catch (err) {
      setSandboxError(err.status === 409
        ? `A task named /${name} already exists — pick another name.`
        : err.status === 404
          ? `Blueprint ${blueprint} was not found.`
          : `Could not save: ${err.message}`);
    }
  }

  async function deleteTask(t) {
    const ok = window.nagentConfirm
      ? await window.nagentConfirm(`Delete the task /${t.name}? The blueprint is kept.`, { confirmLabel: "Delete" })
      : window.confirm(`Delete the task /${t.name}?`);
    if (!ok) return;
    try {
      await apiFetch(`${LIST_PATH}/${encodeURIComponent(t.name)}`, { method: "DELETE" });
      await loadAll(true);
      document.dispatchEvent(new CustomEvent("tasks-changed"));
      setStatus(`Deleted /${t.name}.`, "ok");
    } catch (err) {
      setStatus(`Could not delete: ${err.message}`, "error");
    }
  }

  if (els.refresh) els.refresh.addEventListener("click", loadAll);
  if (els.newBtn) els.newBtn.addEventListener("click", () => openSandbox(null));
  if (els.sandboxClose) els.sandboxClose.addEventListener("click", closeSandbox);
  if (els.fSave) els.fSave.addEventListener("click", saveTask);

  document.addEventListener("modechange", (e) => {
    tabVisible = e.detail && e.detail.mode === "tasks";
    if (tabVisible) loadAll(true);
  });

  if (tabVisible) loadAll(true);

  document.addEventListener("blueprints-changed", () => {
    if (tabVisible) loadAll();
  });

  globalThis.__nagentTasks = {
    async list() {
      const body = await apiFetch(LIST_PATH);
      return (body && body.data) || [];
    },
  };
})();
