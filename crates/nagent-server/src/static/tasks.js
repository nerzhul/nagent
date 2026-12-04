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
    backdrop: document.getElementById("tasks-backdrop"),
    sandboxTitle: document.getElementById("tasks-sandbox-title"),
    sandboxClose: document.getElementById("tasks-sandbox-close"),
    fName: document.getElementById("tasks-f-name"),
    fBlueprint: document.getElementById("tasks-f-blueprint"),
    fParams: document.getElementById("tasks-f-params"),
    fSave: document.getElementById("tasks-f-save"),
    sandboxError: document.getElementById("tasks-sandbox-error"),
  };

  let tabVisible = window.__nagentMode?.current?.() === "tasks";
  let tasks = [];
  let blueprints = [];
  let editingName = null;
  let editingParams = null;
  let paramExtractors = new Map();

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
      const missing = Array.isArray(t.missing_inputs) ? t.missing_inputs : [];
      const invalid = !t.blueprint || missing.length > 0;
      if (invalid) li.classList.add("tasks-item--invalid");

      const main = document.createElement("div");
      main.className = "tasks-item-main";
      const name = document.createElement("code");
      name.className = "tasks-item-name";
      name.textContent = `/${t.name}`;
      main.appendChild(name);
      const desc = document.createElement("span");
      desc.className = "tasks-item-desc";
      if (!t.blueprint) {
        desc.textContent = "blueprint missing";
      } else if (missing.length > 0) {
        desc.textContent = `runs blueprint ${t.blueprint} — missing inputs: ${missing.map((id) => inputLabel(t.blueprint, id)).join(", ")}`;
      } else {
        desc.textContent = `runs blueprint ${t.blueprint}`;
      }
      main.appendChild(desc);

      const actions = document.createElement("div");
      actions.className = "tasks-item-actions";
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "primary tasks-run";
      runBtn.textContent = "Run";
      runBtn.title = "Run now with this task's saved inputs";
      runBtn.addEventListener("click", () => {
        if (window.__nagentBlueprintRun?.runTask) window.__nagentBlueprintRun.runTask(t.name);
        else if (t.blueprint && window.__nagentBlueprints?.openRun) window.__nagentBlueprints.openRun(t.blueprint, { params: t.params });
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

  function inputNodesOf(bp) {
    const nodes = (bp && bp.graph && bp.graph.nodes) || [];
    return nodes.filter((n) => typeof n.type === "string" && n.type.startsWith("input."));
  }

  function inputLabel(bpName, nodeId) {
    const bp = blueprints.find((b) => b.name === bpName);
    const node = bp ? inputNodesOf(bp).find((n) => n.id === nodeId) : null;
    return node ? (node.name || node.id) : nodeId;
  }

  function paramField(labelText, input) {
    const label = document.createElement("label");
    label.className = "tasks-field";
    const span = document.createElement("span");
    span.textContent = labelText;
    label.appendChild(span);
    label.appendChild(input);
    return label;
  }

  function textEl(value, placeholder) {
    const input = document.createElement("input");
    input.type = "text";
    input.value = value || "";
    if (placeholder) input.placeholder = placeholder;
    input.autocomplete = "off";
    input.spellcheck = false;
    return input;
  }

  function selectEl(values, selected) {
    const sel = document.createElement("select");
    for (const v of values) {
      const opt = document.createElement("option");
      opt.value = v;
      opt.textContent = v;
      sel.appendChild(opt);
    }
    sel.value = values.includes(selected) ? selected : values[0];
    window.nagentCombo?.enhance(sel, { filter: true });
    return sel;
  }

  function loadGithubAccounts(sel) {
    apiFetch("/api/integrations/github/accounts")
      .then((body) => {
        const accounts = (body && body.accounts) || [];
        const current = sel.value || "default";
        for (const acc of accounts) {
          const o = document.createElement("option");
          o.value = acc.name;
          o.textContent = acc.is_default ? `${acc.name} (default)` : acc.name;
          sel.appendChild(o);
        }
        if (current && Array.from(sel.options).some((o) => o.value === current)) sel.value = current;
        sel.__comboApi?.refresh();
      })
      .catch(() => {});
  }

  function renderParamFields(bp, savedParams) {
    const host = els.fParams;
    if (!host) return;
    host.textContent = "";
    paramExtractors = new Map();
    const nodes = bp ? inputNodesOf(bp) : [];
    if (nodes.length === 0) {
      host.hidden = true;
      return;
    }
    host.hidden = false;
    const saved = savedParams && typeof savedParams === "object" ? savedParams : {};
    for (const node of nodes) {
      const cfg = node.config && typeof node.config === "object" ? node.config : {};
      const val = saved[node.id] && typeof saved[node.id] === "object" ? saved[node.id] : {};
      const box = document.createElement("div");
      box.className = "tasks-param-node";
      const h = document.createElement("h4");
      h.textContent = `${node.name || node.id} — ${node.type}`;
      box.appendChild(h);
      const fields = {};
      const add = (key, labelText, input) => {
        box.appendChild(paramField(labelText, input));
        fields[key] = input;
      };
      if (node.type === "input.text") {
        const ta = document.createElement("textarea");
        ta.rows = 3;
        ta.value = typeof val.text === "string" ? val.text : (cfg.text || "");
        add("text", "Text (used on every run)", ta);
      } else if (node.type === "input.github_pr") {
        add("repo", "Repo (owner/repo)", textEl(typeof val.repo === "string" ? val.repo : (cfg.repo || ""), "owner/repo"));
        add("number", "PR number (or \"latest\")", textEl(typeof val.number === "string" ? val.number : (cfg.number || "latest"), "42 or latest"));
        const account = selectEl(["default"], typeof val.account === "string" ? val.account : (cfg.account || "default"));
        add("account", "Account", account);
        loadGithubAccounts(account);
        add("mode", "Mode", selectEl(["detail", "diff", "files", "commits", "comments", "reviews", "ci"], val.mode || cfg.mode || "detail"));
      } else if (node.type === "input.shortcut_story") {
        add("mode", "Mode", selectEl(["detail", "comments", "search"], val.mode || cfg.mode || "detail"));
        add("id", "Story id (detail/comments)", textEl(val.id != null ? String(val.id) : (cfg.id != null ? String(cfg.id) : ""), "12345"));
        add("query", "Query (search)", textEl(typeof val.query === "string" ? val.query : (cfg.query || "")));
        const limit = document.createElement("input");
        limit.type = "number";
        limit.min = "1";
        limit.max = "100";
        limit.value = val.limit != null ? String(val.limit) : (cfg.limit != null ? String(cfg.limit) : "10");
        add("limit", "Limit (search)", limit);
      } else {
        const ta = document.createElement("textarea");
        ta.rows = 4;
        ta.spellcheck = false;
        ta.value = JSON.stringify(Object.keys(val).length ? val : cfg, null, 2);
        add("__json", "Fields (JSON)", ta);
      }
      paramExtractors.set(node.id, () => {
        if (node.type === "input.text") return { text: fields.text.value };
        if (node.type === "input.github_pr") {
          return {
            repo: fields.repo.value.trim(),
            number: fields.number.value.trim() || "latest",
            account: fields.account.value,
            mode: fields.mode.value,
          };
        }
        if (node.type === "input.shortcut_story") {
          return {
            mode: fields.mode.value,
            id: fields.id.value.trim(),
            query: fields.query.value.trim(),
            limit: Number(fields.limit.value) || 10,
          };
        }
        try {
          const parsed = JSON.parse(fields.__json.value);
          return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
        } catch (_e) {
          return {};
        }
      });
      host.appendChild(box);
    }
  }

  function loadParamsForBlueprint(bpName, savedParams) {
    if (!bpName) {
      renderParamFields(null, null);
      return;
    }
    apiFetch(`/api/blueprints/${encodeURIComponent(bpName)}`)
      .then((bp) => renderParamFields(bp, savedParams))
      .catch(() => renderParamFields(null, null));
  }

  function collectParams() {
    const params = {};
    for (const [nodeId, extract] of paramExtractors) {
      params[nodeId] = extract();
    }
    return params;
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
    editingParams = t ? t.params : null;
    if (els.sandboxTitle) {
      els.sandboxTitle.textContent = t ? `Edit /${t.name}` : "New task";
    }
    if (els.fName) {
      els.fName.value = t ? t.name : "";
      els.fName.disabled = false;
    }
    const selected = t ? t.blueprint : (blueprints[0] && blueprints[0].name);
    fillBlueprintSelect(selected);
    loadParamsForBlueprint(selected, editingParams);
    setSandboxError("");
    if (els.backdrop) els.backdrop.hidden = false;
    if (els.sandbox) els.sandbox.hidden = false;
    if (els.fName) els.fName.focus();
  }

  function closeSandbox() {
    editingName = null;
    editingParams = null;
    if (els.backdrop) els.backdrop.hidden = true;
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
    const body = { name, blueprint, params: collectParams() };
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
  if (els.backdrop) els.backdrop.addEventListener("click", closeSandbox);
  if (els.fSave) els.fSave.addEventListener("click", saveTask);
  if (els.fBlueprint) {
    els.fBlueprint.addEventListener("change", () => loadParamsForBlueprint(els.fBlueprint.value, editingParams));
  }
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape" && els.sandbox && !els.sandbox.hidden) closeSandbox();
  });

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
