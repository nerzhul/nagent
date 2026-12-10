import { reactive, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const runFormState = reactive({ fields: [], sandboxes: [], sandboxesEnabled: false, sandboxId: "", sandboxError: "" });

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

window.__nagentBlueprintRunForm = {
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

const RunDrawer = {
  setup() {
    const steps = ref([]);
    const outputParts = ref([]);
    const warnings = ref("");
    const actionsVisible = ref(false);
    const diff = reactive({ visible: false, files: [], stats: "", base: "", error: "", truncated: false });

    window.__nagentBlueprintRunView = {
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

    function onApprove(s, decision) {
      if (s.approval && window.__nagentBlueprintRunDecide) {
        window.__nagentBlueprintRunDecide(s.nodeId, s.approval.id, decision);
      }
    }

    function diffLineClass(prefix) {
      return prefix === "+" ? "diff-add" : prefix === "-" ? "diff-del" : "diff-ctx";
    }

    return { steps, outputParts, warnings, actionsVisible, onApprove, diff, diffLineClass };
  },
};

const RunHistory = {
  setup() {
    const runs = ref([]);
    const historyState = ref("rows");
    const historyError = ref("");

    function onView(r) {
      document.dispatchEvent(new CustomEvent("nagent:bp-run-view", { detail: { id: r.id } }));
    }

    function onDelete(r) {
      document.dispatchEvent(new CustomEvent("nagent:bp-run-delete", { detail: { id: r.id } }));
    }

    window.__nagentBlueprintRunHistory = {
      setLoading() {
        historyState.value = "loading";
      },
      setRuns(list) {
        runs.value = Array.isArray(list) ? list : [];
        historyState.value = "rows";
      },
      setError(message) {
        historyError.value = message || "";
        historyState.value = "error";
      },
    };

    return { runs, historyState, historyError, onView, onDelete };
  },
};

function mountBlueprintRunViews() {
  mountApp("#bp-run-drawer", RunDrawer);
  mountApp("#bp-history-list", RunHistory);
  mountApp("#bp-run-form", RunForm);
}

window.addEventListener("app-shell-mounted", mountBlueprintRunViews);
mountBlueprintRunViews();
