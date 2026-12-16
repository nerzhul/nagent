import { runForm, runView } from "/static/blueprint-run-view.js";
// Benign import cycle: blueprint-editor.js imports `blueprintRun` from this
// module while this module imports `blueprintEditor` from it. Every
// cross-module call happens after evaluation (event handlers, async run
// flows), never at module load time.
import { blueprintEditor } from "/static/blueprint-editor.js";
import { feature } from "/static/chat/features.js";
import { router } from "/static/router.js";
import { chat } from "/static/chat.js";

const runModule = (function () {
  "use strict";

  const BASE_PATH = "/api/blueprints";

  // The run drawer lives in the app-shell template. As a module this script
  // evaluates once (on the first shell clone), so collectEls()/wireRunDrawer()
  // re-run on every app-shell-mounted to cover shell re-clones (re-login).
  // The imperative steps/output fallbacks that used els.steps/output/actions
  // are gone: the Vue run drawer (runView) is a static import and always
  // present, so those branches were unreachable.
  const els = {};

  function collectEls() {
    els.drawer = document.getElementById("bp-run-drawer");
    els.title = document.getElementById("bp-run-title");
    els.close = document.getElementById("bp-run-close");
    els.form = document.getElementById("bp-run-form");
    els.copyBtn = document.getElementById("bp-run-copy");
    els.sendBtn = document.getElementById("bp-run-send");
    els.diffDownload = document.getElementById("bp-run-diff-download");
  }

  function wireRunDrawer() {
    if (els.close) els.close.addEventListener("click", closeDrawer);
    if (els.form) els.form.addEventListener("submit", submitRun);
    if (els.copyBtn) els.copyBtn.addEventListener("click", copyOutput);
    if (els.sendBtn) els.sendBtn.addEventListener("click", sendOutput);
    if (els.diffDownload) els.diffDownload.addEventListener("click", downloadRunDiff);
  }

  let currentName = null;
  let currentRunId = null;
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
    const editor = blueprintEditor;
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
    const form = runForm;
    const enabled = feature("sandboxes");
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
    runForm.setFields([]);
    lastOutputText = "";
  }

  function resetSteps() {
    currentRunId = null;
    runView.clearDiff();
    runView.resetSteps();
    if (blueprintEditor?.resetNodeStates) blueprintEditor.resetNodeStates();
  }

  function setStep(nodeId, label, state, detail) {
    mirrorTaskRun("step", { nodeId, label, state, detail });
    runView.setStep(nodeId, label, state, detail);
  }

  let approvalBp = null;

  function setStepApproval(bp, nodeId, approval) {
    approvalBp = bp;
    const label = nodeLabel(bp, nodeId);
    const detail = approval
      ? `needs approval — ${approval.agent}${approval.reason ? `: ${approval.reason}` : ""}`
      : "needs approval";
    mirrorTaskRun("step", { nodeId, label, state: "awaiting", detail });
    runView.setStep(nodeId, label, "awaiting", detail, approval);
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
    runForm.setFields(fields);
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
    const editor = blueprintEditor;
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
      const typedPorts = payload.meta && payload.meta.ports;
      if (typedPorts && typeof typedPorts === "object") {
        const keys = Object.keys(typedPorts);
        if (keys.length) {
          const shown = keys.slice(0, 4).map((k) => {
            const v = typedPorts[k];
            return `${k}=${typeof v === "string" ? v : JSON.stringify(v)}`;
          });
          detail += ` — ports: ${shown.join(", ")}${keys.length > 4 ? "; …" : ""}`;
        }
      }
      const portWarnings = payload.meta && payload.meta.port_warnings;
      if (Array.isArray(portWarnings) && portWarnings.length) {
        const first = portWarnings[0] && portWarnings[0].error ? portWarnings[0].error : "";
        detail += ` — ${portWarnings.length} port warning(s)${first ? `: ${first}` : ""}`;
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
      // HL5: the diff preview now appears on live completion too (it
      // used to load only when re-opening a stored run).
      if (currentName && currentRunId) void loadRunDiff(currentName, currentRunId);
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
    const viewParts = parts.map((p) => ({
      label: nodeLabel(bp, p.node.id),
      format: p.format,
      text: p.text,
      html: p.format === "markdown" ? renderMarkdown(p.text) : null,
    }));
    runView.showResult(
      viewParts,
      result.warnings && result.warnings.length ? result.warnings.join("; ") : "",
    );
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
    const form = runForm;
    const body = { inputs: collectInputs() };
    if (form && feature("sandboxes")) {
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
      router.go("blueprints", "");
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
      runForm.setFields([]);
      const result = run.result;
      const outputs = (result && result.outputs) || {};
      const editor = blueprintEditor;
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
      // HL5 checkpoint UI: the run's local-check summary and any parked
      // approvals (decide a stored/async run without the live SSE).
      runView.setChecks(run.checks || []);
      void loadRunApprovals(name, runId);
    } catch (err) {
      showError(`Could not load run: ${err.message}`);
    }
  }

  async function loadRunApprovals(name, runId) {
    try {
      const body = await apiFetch(`${BASE_PATH}/${encodeURIComponent(name)}/runs/${encodeURIComponent(runId)}/approvals`);
      const rows = (body && body.data) || [];
      runView.setApprovals(rows.filter((a) => a.status === "pending"));
    } catch (_e) {
      runView.setApprovals([]);
    }
  }

  async function decideRunApproval(approvalId, decision) {
    if (!currentName || !currentRunId) return;
    try {
      await apiFetch(
        `${BASE_PATH}/${encodeURIComponent(currentName)}/runs/${encodeURIComponent(currentRunId)}/approvals/${encodeURIComponent(approvalId)}`,
        {
          method: "POST",
          headers: { ...csrfHeaders(), "content-type": "application/json" },
          body: JSON.stringify({ decision }),
        },
      );
      await loadRunApprovals(currentName, currentRunId);
    } catch (err) {
      showError(`Approval failed: ${err.message}`);
    }
  }

  async function checkRunCi() {
    if (!currentName || !currentRunId) return;
    runView.ciStart();
    try {
      const data = await apiFetch(`${BASE_PATH}/${encodeURIComponent(currentName)}/runs/${encodeURIComponent(currentRunId)}/ci`);
      runView.ciResult(data);
    } catch (err) {
      runView.ciError(err.message);
    }
  }

  async function loadRunDiff(name, runId) {
    try {
      const d = await apiFetch(`${BASE_PATH}/${encodeURIComponent(name)}/runs/${encodeURIComponent(runId)}/diff`);
      runView.setDiff(d);
    } catch (e) {
      if (e.status === 400 || e.status === 404) runView.clearDiff();
      else runView.setDiffError(`Could not load diff: ${e.message}`);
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
    chat.sendNew(lastOutputText);
    const btn = document.getElementById("mode-discussion-btn");
    if (btn) btn.click();
  }

  collectEls();
  wireRunDrawer();
  window.addEventListener("app-shell-mounted", () => {
    collectEls();
    wireRunDrawer();
  });

  return {
    blueprintRun: {
      start,
      close: closeDrawer,
      viewRun,
      runTask,
    },
    decideApproval,
    decideRunApproval,
    checkRunCi,
  };
})();

export const blueprintRun = runModule.blueprintRun;
export const decideApproval = runModule.decideApproval;
export const decideRunApproval = runModule.decideRunApproval;
export const checkRunCi = runModule.checkRunCi;
