(function () {
  "use strict";

  const BASE_PATH = "/api/blueprints";

  const els = {
    drawer: document.getElementById("bp-run-drawer"),
    title: document.getElementById("bp-run-title"),
    close: document.getElementById("bp-run-close"),
    form: document.getElementById("bp-run-form"),
    steps: document.getElementById("bp-run-steps"),
    output: document.getElementById("bp-run-output"),
    actions: document.getElementById("bp-run-actions"),
    copyBtn: document.getElementById("bp-run-copy"),
    sendBtn: document.getElementById("bp-run-send"),
    diffDownload: document.getElementById("bp-run-diff-download"),
  };

  let currentName = null;
  let currentRunId = null;
  let stepEls = new Map();
  let lastOutputText = "";
  let running = false;
  let mirrorTasks = null;

  function mirrorTaskRun(phase, detail) {
    if (!mirrorTasks) return;
    document.dispatchEvent(new CustomEvent("nagent:task-run", {
      detail: { phase, task: mirrorTasks.task, blueprint: mirrorTasks.blueprint, ...(detail || {}) },
    }));
  }

  function csrfHeaders() {
    return window.nagentAuth?.csrfHeaders?.() || {};
  }

  function apiFetch(path, options) {
    return window.nagentApi.request(path, options);
  }

  function renderMarkdown(text) {
    return window.nagentMarkdown?.markdownToHtml(text) ?? String(text || "");
  }

  function fmtBytes(n) {
    if (n == null) return "";
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
    return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
  }

  function graphOf(name) {
    const editor = window.__nagentBlueprintEditor;
    if (editor && editor.currentName && editor.currentName() === name) return editor.current();
    return null;
  }

  async function fetchBlueprint(name) {
    const cached = graphOf(name);
    if (cached) return cached;
    return apiFetch(`${BASE_PATH}/${encodeURIComponent(name)}`);
  }

  function inputTextNodes(bp) {
    const g = (bp && bp.graph) || {};
    return (g.nodes || []).filter((n) => n.type === "input.text");
  }

  function outputTextNodes(bp) {
    const g = (bp && bp.graph) || {};
    return (g.nodes || []).filter((n) => n.type === "output.text");
  }

  function extractDiagnostics(text) {
    try {
      const parsed = JSON.parse(text || "");
      const diags = parsed && parsed.data && parsed.data.diagnostics;
      return Array.isArray(diags) ? diags : [];
    } catch (_e) {
      return [];
    }
  }

  function nodeLabel(bp, nodeId) {
    const n = ((bp.graph && bp.graph.nodes) || []).find((x) => x.id === nodeId);
    return n ? (n.name || n.type) : nodeId;
  }

  function openDrawer(name, titleOverride) {
    currentName = name;
    if (els.title) els.title.textContent = titleOverride || `Run ${name}`;
    if (els.drawer) els.drawer.hidden = false;
    void loadSandboxChoices();
  }

  async function loadSandboxChoices() {
    const form = window.__nagentBlueprintRunForm;
    if (!form) return;
    const enabled = !!window.__nagentFeature?.("sandboxes");
    if (!enabled) {
      form.setSandboxes([], false);
      return;
    }
    try {
      const body = await apiFetch("/api/sandboxes");
      form.setSandboxes((body && body.data) || [], true);
    } catch (_err) {
      form.setSandboxes([], true);
    }
  }

  function closeDrawer() {
    running = false;
    if (els.drawer) els.drawer.hidden = true;
    resetSteps();
    window.__nagentBlueprintRunForm?.setFields([]);
    lastOutputText = "";
  }

  function resetSteps() {
    currentRunId = null;
    window.__nagentBlueprintRunView?.clearDiff?.();
    if (window.__nagentBlueprintRunView) {
      window.__nagentBlueprintRunView.resetSteps();
    } else {
      if (els.steps) els.steps.textContent = "";
      if (els.output) els.output.textContent = "";
      if (els.actions) els.actions.hidden = true;
    }
    stepEls = new Map();
    if (window.__nagentBlueprintEditor?.resetNodeStates) window.__nagentBlueprintEditor.resetNodeStates();
  }

  function stepFor(nodeId, label) {
    let li = stepEls.get(nodeId);
    if (!li) {
      li = document.createElement("li");
      li.className = "bp-run-step pending";
      const head = document.createElement("span");
      head.className = "bp-run-step-head";
      head.textContent = label;
      const detail = document.createElement("span");
      detail.className = "bp-run-step-detail";
      li.appendChild(head);
      li.appendChild(detail);
      if (els.steps) els.steps.appendChild(li);
      stepEls.set(nodeId, li);
    }
    return li;
  }

  function setStep(nodeId, label, state, detail) {
    mirrorTaskRun("step", { nodeId, label, state, detail });
    if (window.__nagentBlueprintRunView) {
      window.__nagentBlueprintRunView.setStep(nodeId, label, state, detail);
      return;
    }
    const li = stepFor(nodeId, label);
    li.className = `bp-run-step ${state}`;
    const d = li.querySelector(".bp-run-step-detail");
    if (d) d.textContent = detail || "";
  }

  let approvalBp = null;

  function setStepApproval(bp, nodeId, approval) {
    approvalBp = bp;
    const label = nodeLabel(bp, nodeId);
    const detail = approval
      ? `needs approval — ${approval.agent}${approval.reason ? `: ${approval.reason}` : ""}`
      : "needs approval";
    mirrorTaskRun("step", { nodeId, label, state: "awaiting", detail });
    if (window.__nagentBlueprintRunView) {
      window.__nagentBlueprintRunView.setStep(nodeId, label, "awaiting", detail, approval);
      return;
    }
    const li = stepFor(nodeId, label);
    li.className = "bp-run-step awaiting";
    const d = li.querySelector(".bp-run-step-detail");
    if (d) d.textContent = detail;
    if (approval) {
      const actions = document.createElement("span");
      actions.className = "bp-run-approval-actions";
      for (const decision of ["approved", "denied"]) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = decision === "approved" ? "primary" : "ghost";
        btn.textContent = decision === "approved" ? "Approve" : "Deny";
        btn.addEventListener("click", () => decideApproval(nodeId, approval.id, decision));
        actions.appendChild(btn);
      }
      li.appendChild(actions);
    }
  }

  async function decideApproval(nodeId, approvalId, decision) {
    if (!currentName || !currentRunId) return;
    const url = `${BASE_PATH}/${encodeURIComponent(currentName)}/runs/${encodeURIComponent(currentRunId)}/approvals/${encodeURIComponent(approvalId)}`;
    const label = approvalBp ? nodeLabel(approvalBp, nodeId) : nodeId;
    try {
      await apiFetch(url, {
        method: "POST",
        headers: { ...csrfHeaders(), "content-type": "application/json" },
        body: JSON.stringify({ decision }),
      });
      setStep(nodeId, label, decision === "approved" ? "running" : "failed",
        decision === "approved" ? "approved — running" : "denied");
    } catch (err) {
      showError(`Approval failed: ${err.message}`);
    }
  }

  function buildRunForm(bp, storedParams) {
    const params = inputTextNodes(bp);
    const fields = params.map((node) => {
      const stored = storedParams && storedParams[node.id];
      return {
        nodeId: node.id,
        label: node.name || node.id,
        value: stored && typeof stored.text === "string"
          ? stored.text
          : ((node.config && node.config.text) || ""),
        placeholder: "Value for this run…",
      };
    });
    window.__nagentBlueprintRunForm?.setFields(fields);
  }

  function collectInputs() {
    const inputs = {};
    if (!els.form) return inputs;
    for (const ta of els.form.querySelectorAll("textarea[data-node-id]")) {
      inputs[ta.dataset.nodeId] = ta.value;
    }
    return inputs;
  }

  function handleSseBlock(block, bp) {
    let eventName = "message";
    const dataLines = [];
    for (const line of block.split("\n")) {
      if (line.startsWith("event:")) eventName = line.slice(6).trim();
      else if (line.startsWith("data:")) dataLines.push(line.slice(5).trim());
    }
    const data = dataLines.join("\n");
    if (data === "[DONE]") return false;
    let payload = null;
    try { payload = JSON.parse(data); } catch (_e) { payload = null; }
    const editor = window.__nagentBlueprintEditor;
    if (eventName === "run_started" && payload) {
      currentRunId = payload.run_id || null;
    } else if (eventName === "node_awaiting_approval" && payload) {
      const preview = payload.preview || {};
      const approval = preview.approval_id
        ? { id: preview.approval_id, agent: payload.agent || "", reason: preview.reason || "" }
        : null;
      editor?.setNodeState(payload.node_id, "awaiting", "awaiting approval");
      setStepApproval(bp, payload.node_id, approval);
    } else if (eventName === "node_started" && payload) {
      editor?.setNodeState(payload.node_id, "running", "running…");
      setStep(payload.node_id, nodeLabel(bp, payload.node_id), "running", "running…");
    } else if (eventName === "node_output" && payload) {
      const size = fmtBytes((payload.text || "").length);
      let detail = `done (${size})`;
      if (payload.meta && payload.meta.agent === "local_exec") {
        const diags = extractDiagnostics(payload.text);
        if (diags.length) {
          const head = diags.slice(0, 3).map((d) => `${d.file}:${d.line}:${d.col} ${d.severity}`).join("; ");
          detail = `done (${size}) — ${diags.length} diagnostic(s): ${head}${diags.length > 3 ? "; …" : ""}`;
        }
      }
      editor?.setNodeState(payload.node_id, "done", detail);
      setStep(payload.node_id, nodeLabel(bp, payload.node_id), "done", detail);
    } else if (eventName === "node_skipped" && payload) {
      editor?.setNodeState(payload.node_id, "skipped", payload.reason || "skipped");
      setStep(payload.node_id, nodeLabel(bp, payload.node_id), "skipped", payload.reason || "skipped");
    } else if (eventName === "node_error" && payload) {
      editor?.setNodeState(payload.node_id, "failed", payload.error || "error");
      setStep(payload.node_id, nodeLabel(bp, payload.node_id), "failed", payload.error || "error");
    } else if (eventName === "run_finished" && payload) {
      showResult(bp, payload);
    } else if (eventName === "run_failed" && payload) {
      setStep("__run__", "run", "failed", payload.error || "run failed");
      editor?.setNodeState("__run__", null, "");
    }
    return true;
  }

  function showResult(bp, result) {
    const outputs = (result && result.outputs) || {};
    const outs = outputTextNodes(bp);
    const parts = [];
    for (const node of outs) {
      const o = outputs[node.id];
      if (o && o.text) parts.push({ node, text: o.text, format: (node.config && node.config.format) || "markdown" });
    }
    if (parts.length === 0) {
      for (const [id, o] of Object.entries(outputs)) {
        if (o && o.text) parts.push({ node: { id, name: id, config: { format: "markdown" } }, text: o.text, format: "markdown" });
      }
    }
    lastOutputText = parts.map((p) => p.text).join("\n\n---\n\n");
    if (window.__nagentBlueprintRunView) {
      const viewParts = parts.map((p) => ({
        label: nodeLabel(bp, p.node.id),
        format: p.format,
        text: p.text,
        html: p.format === "markdown" ? renderMarkdown(p.text) : null,
      }));
      window.__nagentBlueprintRunView.showResult(
        viewParts,
        result.warnings && result.warnings.length ? result.warnings.join("; ") : "",
      );
    } else if (els.output) {
      els.output.textContent = "";
      for (const p of parts) {
        const h = document.createElement("h4");
        h.textContent = nodeLabel(bp, p.node.id);
        const div = document.createElement("div");
        div.className = "bp-run-output-body markdown-body";
        if (p.format === "markdown") div.innerHTML = renderMarkdown(p.text);
        else div.textContent = p.text;
        els.output.appendChild(h);
        els.output.appendChild(div);
      }
      if (result.warnings && result.warnings.length) {
        const w = document.createElement("p");
        w.className = "bp-run-warnings";
        w.textContent = `Warnings: ${result.warnings.join("; ")}`;
        els.output.appendChild(w);
      }
      if (els.actions) els.actions.hidden = parts.length === 0;
    }
    setStep("__run__", "run", "done", "finished");
    mirrorTaskRun("result", {
      text: lastOutputText,
      warnings: result.warnings && result.warnings.length ? result.warnings.join("; ") : "",
    });
  }

  function showError(message) {
    const status = document.getElementById("bp-editor-status");
    if (status) {
      status.textContent = message;
      status.dataset.state = "error";
    }
    setStep("__run__", "run", "failed", message);
  }

  async function start(name, opts) {
    let bp;
    try {
      bp = await fetchBlueprint(name);
    } catch (err) {
      showError(`Could not open ${name}: ${err.message}`);
      return;
    }
    openDrawer(name, opts && opts.title);
    resetSteps();
    buildRunForm(bp, opts && opts.params);
  }

  async function streamRun(url, body, bp) {
    const resp = await fetch(url, {
      method: "POST",
      credentials: "same-origin",
      headers: { ...csrfHeaders(), "content-type": "application/json", accept: "text/event-stream" },
      body: JSON.stringify(body),
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const errBody = await resp.json();
        if (errBody && typeof errBody.error === "string") msg = errBody.error;
      } catch (_e) {   }
      throw new Error(msg);
    }
    const reader = resp.body.getReader();
    const dec = new TextDecoder();
    let buf = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buf += dec.decode(value, { stream: true });
      let idx;
      while ((idx = buf.indexOf("\n\n")) >= 0) {
        const block = buf.slice(0, idx);
        buf = buf.slice(idx + 2);
        if (!handleSseBlock(block, bp)) return;
      }
    }
  }

  async function submitRun(ev) {
    ev.preventDefault();
    if (running || !currentName) return;
    const form = window.__nagentBlueprintRunForm;
    const body = { inputs: collectInputs() };
    if (form && window.__nagentFeature?.("sandboxes")) {
      const sid = form.sandboxId?.() || "";
      if (!sid) {
        form.setSandboxError("Pick a sandbox — every run executes inside it.");
        return;
      }
      body.sandbox_id = sid;
    }
    const bp = await fetchBlueprint(currentName);
    resetSteps();
    running = true;
    try {
      await streamRun(
        `${BASE_PATH}/${encodeURIComponent(currentName)}/run`,
        body,
        bp,
      );
    } catch (err) {
      setStep("__run__", "run", "failed", err.message);
    } finally {
      running = false;
    }
  }

  async function runTask(taskName, opts) {
    if (running) return;
    let task = null;
    try {
      const body = await apiFetch("/api/tasks");
      task = ((body && body.data) || []).find((t) => t.name === taskName) || null;
    } catch (err) {
      showError(`Could not load tasks: ${err.message}`);
      return;
    }
    if (!task) {
      showError(`Task /${taskName} not found.`);
      return;
    }
    if (!task.blueprint) {
      showError(`Task /${taskName} has no blueprint anymore.`);
      return;
    }
    let bp;
    try {
      bp = await apiFetch(`/api/tasks/${encodeURIComponent(taskName)}/blueprint`);
    } catch (err) {
      showError(`Could not load blueprint ${task.blueprint}: ${err.message}`);
      return;
    }
    currentName = task.blueprint;
    const stay = !!(opts && opts.stay);
    if (stay) {
      mirrorTasks = { task: taskName, blueprint: task.blueprint };
    } else {
      window.__nagentRouter?.go?.("blueprints");
      openDrawer(task.blueprint, `Run /${taskName}`);
    }
    mirrorTaskRun("start", {});
    resetSteps();
    if (!stay) buildRunForm(bp, task.params);
    running = true;
    try {
      await streamRun(`/api/tasks/${encodeURIComponent(taskName)}/run`, {}, bp);
    } catch (err) {
      setStep("__run__", "run", "failed", err.message);
    } finally {
      running = false;
      if (mirrorTasks) {
        mirrorTaskRun("end", {});
        mirrorTasks = null;
      }
    }
  }

  async function viewRun(name, runId) {
    try {
      const run = await apiFetch(`${BASE_PATH}/${encodeURIComponent(name)}/runs/${encodeURIComponent(runId)}`);
      const bp = await fetchBlueprint(name);
      openDrawer(name);
      resetSteps();
      window.__nagentBlueprintRunForm?.setFields([]);
      const result = run.result;
      const outputs = (result && result.outputs) || {};
      const editor = window.__nagentBlueprintEditor;
      for (const [nodeId, o] of Object.entries(outputs)) {
        if (o && typeof o.text === "string") {
          let detail = fmtBytes(o.text.length);
          const meta = o.meta || {};
          if (meta.agent === "local_exec") {
            const diags = extractDiagnostics(o.text);
            if (diags.length) {
              const head = diags.slice(0, 3).map((d) => `${d.file}:${d.line}:${d.col} ${d.severity}`).join("; ");
              detail = `${detail} — ${diags.length} diagnostic(s): ${head}${diags.length > 3 ? "; …" : ""}`;
            }
          }
          editor?.setNodeState(nodeId, "done", detail);
          setStep(nodeId, nodeLabel(bp, nodeId), "done", detail);
        }
      }
      if (run.status === "failed") {
        setStep("__run__", "run", "failed", run.error || "run failed");
      } else {
        showResult(bp, result || { outputs: {} });
      }
      currentRunId = runId;
      void loadRunDiff(name, runId);
    } catch (err) {
      showError(`Could not load run: ${err.message}`);
    }
  }

  async function loadRunDiff(name, runId) {
    const view = window.__nagentBlueprintRunView;
    if (!view) return;
    try {
      const d = await apiFetch(`${BASE_PATH}/${encodeURIComponent(name)}/runs/${encodeURIComponent(runId)}/diff`);
      view.setDiff(d);
    } catch (err) {
      if (err.status === 400 || err.status === 404) view.clearDiff();
      else view.setDiffError(`Could not load diff: ${err.message}`);
    }
  }

  async function downloadRunDiff() {
    if (!currentName || !currentRunId) return;
    try {
      const text = await apiFetch(`${BASE_PATH}/${encodeURIComponent(currentName)}/runs/${encodeURIComponent(currentRunId)}/diff?format=patch`);
      const blob = new Blob([text], { type: "application/x-patch;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `run-${currentRunId}.patch`;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (err) {
      showError(`Could not download patch: ${err.message}`);
    }
  }

  function copyOutput() {
    if (!lastOutputText) return;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(lastOutputText).catch(() => {});
    }
  }

  function sendOutput() {
    if (!lastOutputText) return;
    const chat = window.__nagentChat;
    if (chat && typeof chat.sendNew === "function") {
      chat.sendNew(lastOutputText);
      const btn = document.getElementById("mode-discussion-btn");
      if (btn) btn.click();
    }
  }

  if (els.close) els.close.addEventListener("click", closeDrawer);
  if (els.form) els.form.addEventListener("submit", submitRun);
  if (els.copyBtn) els.copyBtn.addEventListener("click", copyOutput);
  if (els.sendBtn) els.sendBtn.addEventListener("click", sendOutput);
  if (els.diffDownload) els.diffDownload.addEventListener("click", downloadRunDiff);

  globalThis.__nagentBlueprintRun = {
    start,
    close: closeDrawer,
    viewRun,
    runTask,
  };
  globalThis.__nagentBlueprintRunDecide = decideApproval;
})();
