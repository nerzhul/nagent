(function () {
  "use strict";

  const LIST_PATH = "/api/prompts";

  const els = {
    list: document.getElementById("tasks-list"),
    status: document.getElementById("tasks-status"),
    refresh: document.getElementById("tasks-refresh"),
    newBtn: document.getElementById("tasks-new"),
    sandbox: document.getElementById("tasks-sandbox"),
    sandboxTitle: document.getElementById("tasks-sandbox-title"),
    sandboxClose: document.getElementById("tasks-sandbox-close"),
    fName: document.getElementById("tasks-f-name"),
    fDescription: document.getElementById("tasks-f-description"),
    fPrompt: document.getElementById("tasks-f-prompt"),
    fVariables: document.getElementById("tasks-f-variables"),
    fTry: document.getElementById("tasks-f-try"),
    fSave: document.getElementById("tasks-f-save"),
    sandboxError: document.getElementById("tasks-sandbox-error"),
  };

  let tabVisible = false;
  let prompts = [];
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

  function parseVariablesField(text) {
    return String(text || "")
      .split(",")
      .map((v) => v.trim().toLowerCase())
      .filter((v) => /^[a-z0-9][a-z0-9-_]{0,40}$/.test(v));
  }

  function expandPrompt(prompt, variables, values) {
    let out = String(prompt || "");
    for (const name of variables || []) {
      const val = values && values[name] != null ? String(values[name]) : `{${name}}`;
      out = out.split(`{${name}}`).join(val);
    }
    return out;
  }

  function collectVariableValues(variables) {
    const values = {};
    for (const name of variables) {
      const v = window.prompt(`Value for {${name}}?`, "");
      if (v != null && v !== "") values[name] = v;
    }
    return values;
  }

  async function loadPrompts() {
    if (!tabVisible) return;
    setStatus("Loading…", "loading");
    try {
      const body = await apiFetch(LIST_PATH);
      prompts = (body && body.data) || [];
      setStatus("", "");
      renderList();
    } catch (err) {
      setStatus(`Could not load tasks: ${err.message}`, "error");
    }
  }

  function variableChips(variables) {
    const wrap = document.createElement("span");
    wrap.className = "tasks-var-chips";
    for (const v of variables || []) {
      const chip = document.createElement("code");
      chip.className = "tasks-var-chip";
      chip.textContent = `{${v}}`;
      wrap.appendChild(chip);
    }
    return wrap;
  }

  function renderList() {
    if (!els.list) return;
    els.list.textContent = "";
    if (prompts.length === 0) {
      const li = document.createElement("li");
      li.className = "tasks-empty";
      const text = document.createElement("p");
      text.textContent = "No saved task yet.";
      const hint = document.createElement("p");
      hint.className = "tasks-empty-hint";
      hint.textContent = "Create one in the sandbox: write a prompt once, then re-run it from chat with a /name command.";
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "primary";
      btn.textContent = "+ New task";
      btn.addEventListener("click", () => openSandbox(null));
      li.append(text, hint, btn);
      els.list.appendChild(li);
      return;
    }
    for (const p of prompts) {
      const li = document.createElement("li");
      li.className = "tasks-item";

      const main = document.createElement("div");
      main.className = "tasks-item-main";
      const name = document.createElement("code");
      name.className = "tasks-item-name";
      name.textContent = `/${p.name}`;
      main.appendChild(name);
      const desc = document.createElement("span");
      desc.className = "tasks-item-desc";
      desc.textContent = p.description || p.prompt.slice(0, 100);
      main.appendChild(desc);
      const vars = Array.isArray(p.variables) ? p.variables : [];
      if (vars.length) main.appendChild(variableChips(vars));

      const actions = document.createElement("div");
      actions.className = "tasks-item-actions";
      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "primary tasks-run";
      runBtn.textContent = "Run";
      runBtn.title = "Run this task in chat";
      runBtn.addEventListener("click", () => runPrompt(p));
      const editBtn = document.createElement("button");
      editBtn.type = "button";
      editBtn.className = "ghost";
      editBtn.textContent = "Edit";
      editBtn.addEventListener("click", () => openSandbox(p));
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "ghost danger";
      delBtn.textContent = "Delete";
      delBtn.addEventListener("click", () => deletePrompt(p));
      actions.appendChild(runBtn);
      actions.appendChild(editBtn);
      actions.appendChild(delBtn);

      li.appendChild(main);
      li.appendChild(actions);
      els.list.appendChild(li);
    }
  }

  function detectPlaceholders(text) {
    const found = [];
    const re = /\{([a-z0-9][a-z0-9-_]{0,40})\}/g;
    let m;
    while ((m = re.exec(text || "")) !== null) {
      if (!found.includes(m[1])) found.push(m[1]);
    }
    return found;
  }

  function renderPlaceholderChips() {
    const wrap = document.getElementById("tasks-f-placeholders");
    const chips = document.getElementById("tasks-f-placeholder-chips");
    if (!wrap || !chips) return;
    const detected = detectPlaceholders(els.fPrompt.value);
    chips.textContent = "";
    if (detected.length === 0) {
      wrap.hidden = true;
      return;
    }
    wrap.hidden = false;
    for (const name of detected) {
      const chip = document.createElement("code");
      chip.className = "tasks-var-chip";
      chip.textContent = `{${name}}`;
      chips.appendChild(chip);
    }
  }

  function runPrompt(p) {
    const variables = Array.isArray(p.variables) ? p.variables : [];
    const values = collectVariableValues(variables);
    const expanded = expandPrompt(p.prompt, variables, values);
    switchToChat();
    sendToFreshChat(expanded);
  }

  function sendToFreshChat(text) {
    const chat = window.__nagentChat;
    if (chat && typeof chat.sendNew === "function") {
      chat.sendNew(text);
    } else if (chat && typeof chat.send === "function") {
      chat.send(text);
    } else {
      setStatus("Chat is not available in this view.", "error");
    }
  }

  function switchToChat() {
    const btn = document.getElementById("mode-discussion-btn");
    if (btn) btn.click();
  }

  function openSandbox(p) {
    editingName = p ? p.name : null;
    if (els.sandboxTitle) {
      els.sandboxTitle.textContent = p ? `Edit /${p.name}` : "Sandbox — new task";
    }
    els.fName.value = p ? p.name : "";
    els.fDescription.value = p ? p.description : "";
    els.fPrompt.value = p ? p.prompt : "";
    els.fVariables.value = p && Array.isArray(p.variables) ? p.variables.join(",") : "";
    els.fName.disabled = !!p;
    setSandboxError("");
    if (els.sandbox) els.sandbox.hidden = false;
    renderPlaceholderChips();
    els.fPrompt.focus();
  }

  function closeSandbox() {
    editingName = null;
    if (els.sandbox) els.sandbox.hidden = true;
    setSandboxError("");
  }

  async function savePrompt() {
    setSandboxError("");
    const name = els.fName.value.trim().toLowerCase();
    let variables = parseVariablesField(els.fVariables.value);
    if (variables.length === 0) {
      variables = detectPlaceholders(els.fPrompt.value);
    }
    const body = {
      name,
      description: els.fDescription.value,
      prompt: els.fPrompt.value,
      variables,
    };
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
      await loadPrompts();
      document.dispatchEvent(new CustomEvent("prompts-changed"));
      setStatus(editingName ? "Task updated." : "Task saved.", "ok");
    } catch (err) {
      setSandboxError(err.status === 409
        ? `A task named /${name} already exists — pick another name.`
        : `Could not save: ${err.message}`);
    }
  }

  async function deletePrompt(p) {
    if (!window.confirm(`Delete the task /${p.name}?`)) return;
    try {
      await apiFetch(`${LIST_PATH}/${encodeURIComponent(p.name)}`, { method: "DELETE" });
      await loadPrompts();
      document.dispatchEvent(new CustomEvent("prompts-changed"));
      setStatus(`Deleted /${p.name}.`, "ok");
    } catch (err) {
      setStatus(`Could not delete: ${err.message}`, "error");
    }
  }

  function tryInChat() {
    setSandboxError("");
    const variables = parseVariablesField(els.fVariables.value);
    const values = collectVariableValues(variables);
    const expanded = expandPrompt(els.fPrompt.value, variables, values);
    if (!expanded.trim()) {
      setSandboxError("Write a prompt in the sandbox first.");
      return;
    }
    switchToChat();
    const chat = window.__nagentChat;
    if (chat && typeof chat.sendNew === "function") {
      chat.sendNew(expanded);
    } else if (chat && typeof chat.send === "function") {
      chat.send(expanded);
    } else {
      setSandboxError("Chat is not available in this view.");
    }
  }

  if (els.refresh) els.refresh.addEventListener("click", loadPrompts);
  if (els.newBtn) els.newBtn.addEventListener("click", () => openSandbox(null));
  if (els.sandboxClose) els.sandboxClose.addEventListener("click", closeSandbox);
  if (els.fSave) els.fSave.addEventListener("click", savePrompt);
  if (els.fTry) els.fTry.addEventListener("click", tryInChat);
  if (els.fPrompt) els.fPrompt.addEventListener("input", renderPlaceholderChips);

  document.addEventListener("modechange", (e) => {
    tabVisible = e.detail && e.detail.mode === "tasks";
    if (tabVisible) loadPrompts();
  });

  globalThis.__nagentPrompts = {
    async list() {
      const body = await apiFetch(LIST_PATH);
      return (body && body.data) || [];
    },
    expand: expandPrompt,
  };
})();
