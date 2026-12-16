import { reactive, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
// Benign import cycle: blueprint-run.js imports `runForm`/`runView` from
// this module while this module imports `decideApproval` from it. Every
// cross-module call happens after evaluation (event handlers), never at
// module load time.
import { decideApproval, decideRunApproval, checkRunCi } from "/static/blueprint-run.js";

const runFormState = reactive({ fields: [], sandboxes: [], sandboxesEnabled: false, sandboxId: "", sandboxError: "" });

// Module-level drawer state: blueprint-run.js pushes run progress through
// `runView` without a window bridge, and the state survives a shell re-clone.
const steps = ref([]);
const outputParts = ref([]);
const warnings = ref("");
const actionsVisible = ref(false);
const diff = reactive({ visible: false, files: [], stats: "", base: "", error: "", truncated: false });
// HL5 checkpoint UI: the run's local-check summary (exit codes of the
// `tool.local_exec` nodes), the CI conclusion of the run's head sha, and
// the parked approvals of a stored run (decide without the live SSE).
const checks = ref([]);
const ci = reactive({ visible: false, loading: false, error: "", conclusion: "", detail: "", url: "", jobs: [] });
const approvals = ref([]);

function resetCi() {
  ci.visible = false;
  ci.loading = false;
  ci.error = "";
  ci.conclusion = "";
  ci.detail = "";
  ci.url = "";
  ci.jobs = [];
}

export const runForm = {
  setFields(fields) {
    runFormState.fields = Array.isArray(fields) ? fields : [];
    runFormState.sandboxError = "";
  },
  setSandboxes(list, enabled) {
    runFormState.sandboxes = Array.isArray(list) ? list : [];
    runFormState.sandboxesEnabled = !!enabled;
    if (!runFormState.sandboxId && runFormState.sandboxes.length) {
      runFormState.sandboxId = runFormState.sandboxes[0].id;
    }
    runFormState.sandboxError = "";
  },
  setSandboxError(message) {
    runFormState.sandboxError = message || "";
  },
  sandboxId() {
    return runFormState.sandboxId;
  },
};

export const runView = {
  resetSteps() {
    steps.value = [];
    outputParts.value = [];
    warnings.value = "";
    actionsVisible.value = false;
    diff.visible = false;
    diff.files = [];
    diff.stats = "";
    diff.base = "";
    diff.error = "";
    diff.truncated = false;
    checks.value = [];
    resetCi();
    approvals.value = [];
  },
  setDiff(d) {
    diff.files = Array.isArray(d?.files) ? d.files : [];
    diff.base = d?.base || "";
    diff.truncated = !!d?.truncated;
    const s = d?.stats;
    diff.stats = s ? `${s.files} file(s) +${s.added} -${s.deleted}` : "";
    diff.error = "";
    diff.visible = true;
  },
  setDiffError(message) {
    diff.error = message || "";
    diff.files = [];
    diff.stats = "";
    diff.base = "";
    diff.visible = true;
  },
  clearDiff() {
    diff.visible = false;
    diff.files = [];
    diff.stats = "";
    diff.base = "";
    diff.error = "";
    diff.truncated = false;
  },
  setChecks(list) {
    checks.value = Array.isArray(list) ? list : [];
  },
  ciStart() {
    ci.visible = true;
    ci.loading = true;
    ci.error = "";
    ci.conclusion = "";
    ci.detail = "";
    ci.url = "";
    ci.jobs = [];
  },
  ciResult(data) {
    ci.loading = false;
    ci.conclusion = (data && data.conclusion) || "";
    ci.detail = (data && data.detail) || "";
    ci.url = (data && data.url) || "";
    ci.jobs = Array.isArray(data && data.jobs) ? data.jobs : [];
  },
  ciError(message) {
    ci.loading = false;
    ci.error = message || "Could not load CI";
  },
  setApprovals(list) {
    approvals.value = Array.isArray(list) ? list : [];
  },
  setStep(nodeId, label, state, detail, approval) {
    const existing = steps.value.find((s) => s.nodeId === nodeId);
    if (existing) {
      existing.label = label;
      existing.state = state;
      existing.detail = detail || "";
      existing.approval = approval || null;
    } else {
      steps.value = [...steps.value, { nodeId, label, state, detail: detail || "", approval: approval || null }];
    }
  },
  showResult(parts, warningsText) {
    outputParts.value = Array.isArray(parts) ? parts : [];
    warnings.value = warningsText || "";
    actionsVisible.value = outputParts.value.length > 0;
  },
};

const RunForm = {
  setup() {
    return { runFormState };
  },
  template: `
    <label v-if="runFormState.sandboxesEnabled" class="tasks-field bp-run-field">
      <span>Sandbox — required; the run executes inside it</span>
      <select v-model="runFormState.sandboxId" data-combo-skip>
        <option value="" disabled>Pick a sandbox…</option>
        <option v-for="sb in runFormState.sandboxes" :key="sb.id" :value="sb.id">{{ sb.name }}</option>
      </select>
    </label>
    <p v-if="runFormState.sandboxError" class="tasks-error" role="alert">{{ runFormState.sandboxError }}</p>
    <p v-if="!runFormState.fields.length && !runFormState.sandboxesEnabled" class="bp-run-form-empty">This blueprint has no input.text parameter.</p>
    <label v-for="f in runFormState.fields" :key="f.nodeId" class="tasks-field bp-run-field">
      <span>{{ f.label }}</span>
      <textarea rows="3" :placeholder="f.placeholder || null" v-model="f.value" :data-node-id="f.nodeId"></textarea>
    </label>
    <div v-if="runFormState.fields.length || runFormState.sandboxesEnabled" class="tasks-sandbox-actions">
      <button type="submit" class="primary">Start run</button>
    </div>`,
};

const RunDrawer = {
  setup() {
    function onApprove(s, decision) {
      if (s.approval) {
        decideApproval(s.nodeId, s.approval.id, decision);
      }
    }

    function onRunApprove(a, decision) {
      decideRunApproval(a.id, decision);
    }

    function onCheckCi() {
      checkRunCi();
    }

    function diffLineClass(prefix) {
      return prefix === "+" ? "diff-add" : prefix === "-" ? "diff-del" : "diff-ctx";
    }

    return {
      steps, outputParts, warnings, actionsVisible, onApprove, onRunApprove,
      onCheckCi, diff, diffLineClass, checks, ci, approvals,
    };
  },
};

function mountBlueprintRunViews() {
  // Fresh drawer state per mount (the shell may have been re-cloned after a
  // logout/login); runFormState keeps its original module-level lifetime.
  steps.value = [];
  outputParts.value = [];
  warnings.value = "";
  actionsVisible.value = false;
  diff.visible = false;
  diff.files = [];
  diff.stats = "";
  diff.base = "";
  diff.error = "";
  diff.truncated = false;
  checks.value = [];
  resetCi();
  approvals.value = [];
  mountApp("#bp-run-drawer", RunDrawer);
  mountApp("#bp-run-form", RunForm);
}

window.addEventListener("app-shell-mounted", mountBlueprintRunViews);
mountBlueprintRunViews();
