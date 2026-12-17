import { computed, reactive, ref, onMounted, onBeforeUnmount } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, formatDateTime } from "/static/vue-support.js";
import { Markdown, PageHeader, StatusPill } from "/static/vue-components.js";
import { feature, subscribeFeatures } from "/static/chat/features.js";
import { blueprintRun } from "/static/blueprint-run.js";
import { blueprintsView } from "/static/blueprints-view.js";
import { mode } from "/static/mode.js";
import { router } from "/static/router.js";

const LIST_PATH = "/api/tasks";
const BLUEPRINTS_PATH = "/api/blueprints";
const RECENT_RUNS_PATH = "/api/tasks/runs?limit=25";

// Stable export the command palette and slash menu import; the
// implementation object is recreated by setup() on every mount so a shell
// re-clone (re-login) never shows the previous user's tasks.
let impl = null;

export const tasksView = {
  list: () => impl?.list(),
};

const TasksView = {
  components: { Markdown, PageHeader, StatusPill },
  setup() {
    const api = useApi();
    const tabVisible = ref(mode.current() === "tasks");
    const tasks = ref([]);
    const blueprints = ref([]);
    const statusText = ref("");
    const statusState = ref("");
    const runs = ref([]);
    const runsError = ref("");
    const activeRun = ref(null);
    const activeRunProgress = computed(() => {
      const steps = activeRun.value?.steps || [];
      if (!steps.length) return "";
      const settled = steps.filter((s) => s.state === "done" || s.state === "failed" || s.state === "skipped").length;
      return `${settled}/${steps.length} nodes`;
    });
    const expandedRunId = ref(null);
    const runDetail = ref(null);
    const runDetailError = ref("");
    const runDetailLoading = ref(false);
    const runOutputs = computed(() => {
      const outputs = runDetail.value?.result?.outputs;
      if (!outputs || typeof outputs !== "object") return {};
      const out = {};
      for (const [nodeId, o] of Object.entries(outputs)) {
        if (o && typeof o.text === "string" && o.text) out[nodeId] = o;
      }
      return out;
    });
    const sandboxOpen = ref(false);
    const sandboxTitle = ref("New task");
    const sandboxError = ref("");
    const paramsHidden = ref(true);
    const fParams = ref(null);
    const sandbox = reactive({ name: "", blueprint: "", sandboxId: "" });

    const sandboxesEnabled = ref(feature("sandboxes"));
    const sandboxesList = ref([]);

    // Reminders & timers (consolidated plan §3.1 L1) — the Tasks-tab
    // view of the same activity data the chat header's drawer shows.
    // Gated by the `reminders` feature flag; hidden entirely when the
    // subsystem is off.
    const remindersEnabled = ref(feature("reminders"));
    const activityRows = ref([]);
    const activityBusy = ref(null);

    async function loadReminders() {
      if (!remindersEnabled.value) {
        activityRows.value = [];
        return;
      }
      try {
        const [remindersBody, timersBody] = await Promise.all([
          api.get("/api/reminders").catch(() => ({ data: [] })),
          api.get("/api/timers").catch(() => ({ data: [] })),
        ]);
        const reminderRows = ((remindersBody && remindersBody.data) || []).map((r) => ({
          kind: "reminder",
          id: r.id,
          message: r.message,
          fire_at: r.fire_at,
          status: r.status,
        }));
        const timerRows = ((timersBody && timersBody.data) || []).map((r) => ({
          kind: "timer",
          id: r.id,
          message: r.message,
          fire_at: r.fire_at,
          status: "pending",
        }));
        activityRows.value = [...reminderRows, ...timerRows].sort((a, b) =>
          String(a.fire_at).localeCompare(String(b.fire_at)),
        );
      } catch (_err) {
        activityRows.value = [];
      }
    }

    async function cancelActivity(row) {
      if (!row) return;
      activityBusy.value = row.id;
      try {
        const path = row.kind === "timer"
          ? `/api/timers/${row.id}/cancel`
          : `/api/reminders/${row.id}/cancel`;
        await api.post(path, {});
        await loadReminders();
        // Keep the chat header's activity drawer in sync.
        document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
      } catch (err) {
        setStatus(`Could not cancel: ${err.data?.error || err.message}`, "error");
      } finally {
        activityBusy.value = null;
      }
    }

    async function loadSandboxes() {
      if (!sandboxesEnabled.value) { sandboxesList.value = []; return; }
      try {
        const body = await api.get("/api/sandboxes");
        sandboxesList.value = (body && body.data) || [];
      } catch (_err) {
        sandboxesList.value = [];
      }
    }

    function sandboxNameFor(t) {
      if (!t || !t.sandbox_id) return "";
      const sb = sandboxesList.value.find((s) => s.id === t.sandbox_id);
      return sb ? sb.name : t.sandbox_id;
    }
    let editingName = null;
    let editingParams = null;
    let paramExtractors = new Map();
    const schedules = ref([]);
    const schedOpen = ref(false);
    const schedTask = ref(null);
    const schedExisting = ref(null);
    const schedError = ref("");
    const schedForm = reactive({ cron: "", enabled: true, autonomy: "l2", report: "chat_session" });

    // Webhook bindings + polling monitors (plan 1797490828000, P1-4).
    // A binding maps (repo, event) → this task; a monitor polls a repo
    // and runs this task when the cursor advances. Both are managed from
    // a sandbox opened on the task row, like the schedule.
    const bindings = ref([]);
    const monitors = ref([]);
    const webhookOpen = ref(false);
    const webhookTask = ref(null);
    const webhookError = ref("");
    const webhookForm = reactive({ repo: "", event: "pull_request", enabled: true });
    const monitorOpen = ref(false);
    const monitorTask = ref(null);
    const monitorError = ref("");
    const monitorForm = reactive({ name: "", repo: "", kind: "github_prs", interval_secs: 300, enabled: true });
    const WEBHOOK_EVENTS = ["pull_request", "issues", "issue_comment", "push", "check_run", "check_suite", "workflow_run", "*"];
    const MONITOR_KINDS = ["github_prs"];

    function setStatus(message, state) {
      statusText.value = message || "";
      statusState.value = state || "";
    }

    function setSandboxError(message) {
      sandboxError.value = message || "";
    }

    async function loadAll(force) {
      if (!tabVisible.value && !force) return;
      setStatus("Loading…", "loading");
      try {
        const [tasksBody, bpBody, schedBody, bindingsBody, monitorsBody] = await Promise.all([
          api.get(LIST_PATH),
          api.get(BLUEPRINTS_PATH).catch(() => ({ data: [] })),
          api.get("/api/schedules").catch(() => ({ data: [] })),
          api.get("/api/webhook-bindings").catch(() => ({ data: [] })),
          api.get("/api/monitors").catch(() => ({ data: [] })),
        ]);
        tasks.value = (tasksBody && tasksBody.data) || [];
        blueprints.value = (bpBody && bpBody.data) || [];
        schedules.value = (schedBody && schedBody.data) || [];
        bindings.value = (bindingsBody && bindingsBody.data) || [];
        monitors.value = (monitorsBody && monitorsBody.data) || [];
        setStatus("", "");
        loadRuns();
        loadSandboxes();
        loadReminders();
      } catch (err) {
        setStatus(`Could not load tasks: ${err.message}`, "error");
      }
    }

    function schedFor(t) {
      if (!t) return null;
      return schedules.value.find((s) => s.task === t.name) || null;
    }

    async function openSchedule(t) {
      schedTask.value = t;
      schedExisting.value = null;
      schedError.value = "";
      schedForm.cron = "";
      schedForm.enabled = true;
      schedForm.autonomy = "l2";
      schedForm.report = "chat_session";
      schedOpen.value = true;
      try {
        const s = await api.get(`${LIST_PATH}/${encodeURIComponent(t.name)}/schedule`);
        schedExisting.value = s && typeof s === "object" ? s : null;
        if (schedExisting.value) {
          schedForm.cron = schedExisting.value.cron || "";
          schedForm.enabled = schedExisting.value.enabled !== false;
          schedForm.autonomy = schedExisting.value.autonomy || "l2";
          schedForm.report = schedExisting.value.report || "chat_session";
        }
      } catch (err) {
        if (err.status !== 404) {
          schedError.value = `Could not load schedule: ${err.data?.error || err.message}`;
        }
      }
    }

    function closeSchedule() {
      schedOpen.value = false;
      schedTask.value = null;
      schedExisting.value = null;
      schedError.value = "";
    }

    async function saveSchedule() {
      if (!schedTask.value) return;
      schedError.value = "";
      const cron = (schedForm.cron || "").trim();
      if (!cron) {
        schedError.value = "Enter a cron expression, e.g. 0 9 * * *";
        return;
      }
      try {
        await api.put(`${LIST_PATH}/${encodeURIComponent(schedTask.value.name)}/schedule`, {
          cron,
          enabled: !!schedForm.enabled,
          autonomy: schedForm.autonomy,
          report: schedForm.report,
        });
        const name = schedTask.value.name;
        closeSchedule();
        await loadAll(true);
        setStatus(`Schedule saved for /${name}.`, "ok");
      } catch (err) {
        schedError.value = err.data?.error || err.message;
      }
    }

    async function deleteSchedule() {
      if (!schedTask.value) return;
      const name = schedTask.value.name;
      const ok = await window.nagentConfirm(`Remove the schedule of /${name}? Runs already made are kept.`, { confirmLabel: "Remove" });
      if (!ok) return;
      schedError.value = "";
      try {
        await api.del(`${LIST_PATH}/${encodeURIComponent(name)}/schedule`);
        closeSchedule();
        await loadAll(true);
        setStatus(`Schedule removed from /${name}.`, "ok");
      } catch (err) {
        schedError.value = err.data?.error || err.message;
      }
    }

    async function runScheduleNow() {
      if (!schedTask.value) return;
      schedError.value = "";
      try {
        const body = await api.post(`${LIST_PATH}/${encodeURIComponent(schedTask.value.name)}/schedule/run-now`, {});
        setStatus(`Run started for /${schedTask.value.name} (id ${body?.run_id || "?"}).`, "ok");
        setTimeout(() => loadRuns(), 1500);
      } catch (err) {
        schedError.value = err.status === 429
          ? "Background run slots are busy — retry in a few seconds."
          : err.data?.error || err.message;
      }
    }

    function bindingsFor(t) {
      if (!t) return [];
      return bindings.value.filter((b) => b.task === t.name);
    }
    function monitorsFor(t) {
      if (!t) return [];
      return monitors.value.filter((m) => m.task === t.name);
    }

    async function openWebhook(t) {
      webhookTask.value = t;
      webhookError.value = "";
      webhookForm.repo = "";
      webhookForm.event = "pull_request";
      webhookForm.enabled = true;
      webhookOpen.value = true;
    }
    function closeWebhook() {
      webhookOpen.value = false;
      webhookTask.value = null;
      webhookError.value = "";
    }
    async function saveWebhook() {
      if (!webhookTask.value) return;
      webhookError.value = "";
      const repo = (webhookForm.repo || "").trim();
      const event = (webhookForm.event || "").trim();
      if (!repo || !event) {
        webhookError.value = "Enter a repo (owner/repo or *) and an event.";
        return;
      }
      try {
        await api.post("/api/webhook-bindings", {
          repo,
          event,
          task: webhookTask.value.name,
          enabled: !!webhookForm.enabled,
        });
        await loadAll(true);
        setStatus(`Webhook binding added for /${webhookTask.value.name}.`, "ok");
        webhookForm.repo = "";
      } catch (err) {
        webhookError.value = err.data?.error || err.message;
      }
    }
    async function deleteBinding(b) {
      const ok = await window.nagentConfirm(
        `Remove the webhook binding ${b.repo} / ${b.event}? Future deliveries for it are ignored.`,
        { confirmLabel: "Remove" },
      );
      if (!ok) return;
      try {
        await api.del(`/api/webhook-bindings/${encodeURIComponent(b.id)}`);
        await loadAll(true);
        setStatus("Webhook binding removed.", "ok");
      } catch (err) {
        setStatus(err.data?.error || err.message, "error");
      }
    }

    async function openMonitor(t) {
      monitorTask.value = t;
      monitorError.value = "";
      monitorForm.name = "";
      monitorForm.repo = "";
      monitorForm.kind = "github_prs";
      monitorForm.interval_secs = 300;
      monitorForm.enabled = true;
      monitorOpen.value = true;
    }
    function closeMonitor() {
      monitorOpen.value = false;
      monitorTask.value = null;
      monitorError.value = "";
    }
    async function saveMonitor() {
      if (!monitorTask.value) return;
      monitorError.value = "";
      const name = (monitorForm.name || "").trim();
      const repo = (monitorForm.repo || "").trim();
      if (!name || !repo) {
        monitorError.value = "Enter a name and a repo (owner/repo).";
        return;
      }
      try {
        await api.post("/api/monitors", {
          name,
          repo,
          kind: monitorForm.kind,
          interval_secs: Number(monitorForm.interval_secs) || 300,
          task: monitorTask.value.name,
          enabled: !!monitorForm.enabled,
        });
        await loadAll(true);
        setStatus(`Monitor "${name}" added for /${monitorTask.value.name}.`, "ok");
        monitorForm.name = "";
        monitorForm.repo = "";
      } catch (err) {
        monitorError.value = err.data?.error || err.message;
      }
    }
    async function deleteMonitor(m) {
      const ok = await window.nagentConfirm(`Remove the monitor "${m.name}"?`, { confirmLabel: "Remove" });
      if (!ok) return;
      try {
        await api.del(`/api/monitors/${encodeURIComponent(m.id)}`);
        await loadAll(true);
        setStatus("Monitor removed.", "ok");
      } catch (err) {
        setStatus(err.data?.error || err.message, "error");
      }
    }

    async function loadRuns() {
      try {
        const body = await api.get(RECENT_RUNS_PATH);
        runs.value = (body && body.data) || [];
        runsError.value = "";
      } catch (err) {
        runsError.value = `Could not load runs: ${err.data?.error || err.message}`;
      }
    }

    function fmtRunDate(iso) {
      return formatDateTime(iso);
    }

    function inputNodesOf(bp) {
      const nodes = (bp && bp.graph && bp.graph.nodes) || [];
      return nodes.filter((n) => typeof n.type === "string" && n.type.startsWith("input."));
    }

    function inputLabel(bpName, nodeId) {
      const bp = blueprints.value.find((b) => b.name === bpName);
      const node = bp ? inputNodesOf(bp).find((n) => n.id === nodeId) : null;
      return node ? (node.name || node.id) : nodeId;
    }

    function isInvalid(t) {
      const missing = Array.isArray(t.missing_inputs) ? t.missing_inputs : [];
      return !t.blueprint || missing.length > 0;
    }

    function descFor(t) {
      const missing = Array.isArray(t.missing_inputs) ? t.missing_inputs : [];
      if (!t.blueprint) return "blueprint missing";
      if (missing.length > 0) {
        return `runs blueprint ${t.blueprint} — missing inputs: ${missing.map((id) => inputLabel(t.blueprint, id)).join(", ")}`;
      }
      return `runs blueprint ${t.blueprint}`;
    }

    function runTask(t) {
      // The openRun fallback below was only reachable when the run API was
      // missing; with the static import it always exists.
      blueprintRun.runTask(t.name, { stay: true });
    }

    async function toggleRun(r) {
      if (!r || !r.blueprint || !r.id) return;
      if (expandedRunId.value === r.id) {
        expandedRunId.value = null;
        return;
      }
      expandedRunId.value = r.id;
      runDetail.value = null;
      runDetailError.value = "";
      runDetailLoading.value = true;
      try {
        const body = await api.get(`/api/blueprints/${encodeURIComponent(r.blueprint)}/runs/${encodeURIComponent(r.id)}`);
        runDetail.value = body && body.data && typeof body.data === "object" ? body.data : body;
      } catch (err) {
        runDetailError.value = (err && err.data && err.data.error) || err.message;
      } finally {
        runDetailLoading.value = false;
      }
    }

    function openActiveInEditor() {
      if (!activeRun.value) return;
      router.go("blueprints", "");
      if (activeRun.value.blueprint) {
        blueprintsView.openRun(activeRun.value.blueprint, { title: `Run /${activeRun.value.task}` });
      }
    }

    function dismissActiveRun() {
      activeRun.value = null;
    }

    document.addEventListener("nagent:task-run", (e) => {
      if (!tabVisible.value) return;
      const d = e.detail || {};
      if (d.phase === "start") {
        activeRun.value = {
          task: d.task || "",
          blueprint: d.blueprint || "",
          status: "running",
          steps: [],
          resultText: "",
          warnings: "",
        };
        return;
      }
      const cur = activeRun.value;
      if (!cur) return;
      if (d.phase === "step") {
        const existing = cur.steps.find((s) => s.nodeId === d.nodeId);
        if (existing) {
          existing.label = d.label;
          existing.state = d.state;
          existing.detail = d.detail || "";
        } else {
          cur.steps.push({ nodeId: d.nodeId, label: d.label, state: d.state, detail: d.detail || "" });
        }
      } else if (d.phase === "result") {
        cur.resultText = d.text || "";
        cur.warnings = d.warnings || "";
      } else if (d.phase === "end") {
        cur.status = cur.steps.some((s) => s.state === "failed") ? "failed" : "ok";
        loadRuns();
      }
    });

    function editBlueprint(t) {
      if (t.blueprint) blueprintsView.openEditor(t.blueprint);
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
      api.get("/api/integrations/github/accounts")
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
      const host = fParams.value;
      if (!host) return;
      host.textContent = "";
      paramExtractors = new Map();
      const nodes = bp ? inputNodesOf(bp) : [];
      if (nodes.length === 0) {
        paramsHidden.value = true;
        return;
      }
      paramsHidden.value = false;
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
          add("number", 'PR number (or "latest")', textEl(typeof val.number === "string" ? val.number : (cfg.number || "latest"), "42 or latest"));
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
      api.get(`/api/blueprints/${encodeURIComponent(bpName)}`)
        .then((bp) => renderParamFields(bp, savedParams))
        .catch(() => renderParamFields(null, null));
    }

    function onBlueprintChange() {
      loadParamsForBlueprint(sandbox.blueprint, editingParams);
    }

    function collectParams() {
      const params = {};
      for (const [nodeId, extract] of paramExtractors) {
        params[nodeId] = extract();
      }
      return params;
    }

    function openSandbox(t) {
      editingName = t ? t.name : null;
      editingParams = t ? t.params : null;
      sandboxTitle.value = t ? `Edit /${t.name}` : "New task";
      sandbox.name = t ? t.name : "";
      sandbox.blueprint = t ? t.blueprint : (blueprints.value[0] && blueprints.value[0].name) || "";

      sandbox.sandboxId = (t && t.sandbox_id) || "";
      loadParamsForBlueprint(sandbox.blueprint, editingParams);
      loadSandboxes().then(() => {
        if (!t && !sandbox.sandboxId && sandboxesList.value.length) {
          sandbox.sandboxId = sandboxesList.value[0].id;
        }
      });
      setSandboxError("");
      sandboxOpen.value = true;
      requestAnimationFrame(() => document.getElementById("tasks-f-name")?.focus());
    }

    function closeSandbox() {
      editingName = null;
      editingParams = null;
      sandboxOpen.value = false;
      setSandboxError("");
    }

    async function saveTask() {
      setSandboxError("");
      const name = (sandbox.name || "").trim().toLowerCase();
      const blueprint = sandbox.blueprint || "";
      if (!name) {
        setSandboxError("Pick a name for the /name command.");
        return;
      }
      if (!blueprint) {
        setSandboxError("Pick a blueprint — create one in the Blueprints tab first.");
        return;
      }
      if (sandboxesEnabled.value && !sandbox.sandboxId) {
        setSandboxError(sandboxesList.value.length
          ? "Pick a sandbox — task runs execute inside it."
          : "Create a sandbox in the Sandboxes tab first — task runs execute inside one.");
        return;
      }

      const body = {
        name,
        blueprint,
        params: collectParams(),
        sandbox: sandbox.sandboxId || null,
      };
      try {
        if (editingName) {
          await api.put(`${LIST_PATH}/${encodeURIComponent(editingName)}`, body);
        } else {
          await api.post(LIST_PATH, body);
        }
        const wasEditing = !!editingName;
        closeSandbox();
        await loadAll(true);
        document.dispatchEvent(new CustomEvent("tasks-changed"));
        setStatus(wasEditing ? "Task updated." : "Task saved.", "ok");
      } catch (err) {
        setSandboxError(err.status === 409
          ? `A task named /${name} already exists — pick another name.`
          : err.status === 404
            ? `Blueprint ${blueprint} was not found.`
            : `Could not save: ${err.data?.error || err.message}`);
      }
    }

    async function deleteTask(t) {
      const ok = await window.nagentConfirm(`Delete the task /${t.name}? The blueprint is kept.`, { confirmLabel: "Delete" });
      if (!ok) return;
      try {
        await api.del(`${LIST_PATH}/${encodeURIComponent(t.name)}`);
        await loadAll(true);
        document.dispatchEvent(new CustomEvent("tasks-changed"));
        setStatus(`Deleted /${t.name}.`, "ok");
      } catch (err) {
        setStatus(`Could not delete: ${err.data?.error || err.message}`, "error");
      }
    }

    async function deleteRun(r) {
      if (!r || !r.blueprint || !r.id) return;
      const label = r.task ? `/${r.task}` : r.blueprint;
      const ok = await window.nagentConfirm(
        `Delete this run of ${label}? Its events and artifacts are removed too.`,
        { confirmLabel: "Delete" },
      );
      if (!ok) return;
      try {
        await api.del(`/api/blueprints/${encodeURIComponent(r.blueprint)}/runs/${encodeURIComponent(r.id)}`);
        if (expandedRunId.value === r.id) {
          expandedRunId.value = null;
          runDetail.value = null;
        }
        await loadRuns();
        setStatus("Run deleted.", "ok");
      } catch (err) {
        setStatus(`Could not delete the run: ${err.data?.error || err.message}`, "error");
      }
    }

    document.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape") {
        if (sandboxOpen.value) closeSandbox();
        else if (schedOpen.value) closeSchedule();
        else if (webhookOpen.value) closeWebhook();
        else if (monitorOpen.value) closeMonitor();
      }
    });

    document.addEventListener("modechange", (e) => {
      tabVisible.value = !!(e.detail && e.detail.mode === "tasks");
      if (tabVisible.value) loadAll(true);
    });

    const AUTO_REFRESH_MS = 2 * 60 * 1000;
    let autoRefreshTimer = null;
    onMounted(() => {
      autoRefreshTimer = setInterval(() => loadAll(), AUTO_REFRESH_MS);
    });
    onBeforeUnmount(() => {
      if (autoRefreshTimer) clearInterval(autoRefreshTimer);
    });

    subscribeFeatures((f) => {
      sandboxesEnabled.value = Boolean(f && f.sandboxes);
      if (sandboxesEnabled.value) loadSandboxes();
      else sandboxesList.value = [];
      remindersEnabled.value = Boolean(f && f.reminders);
      if (remindersEnabled.value) loadReminders();
      else activityRows.value = [];
    });
    if (sandboxesEnabled.value) loadSandboxes();
    if (remindersEnabled.value) loadReminders();

    // A reminder or timer firing elsewhere (chat bubble path) changes
    // the live set — refresh when this tab is the visible one.
    document.addEventListener("nagent:activity-changed", () => {
      if (tabVisible.value) loadReminders();
    });

    document.addEventListener("blueprints-changed", () => {
      if (tabVisible.value) loadAll(true);
    });

    if (tabVisible.value) loadAll(true);

    impl = {
      async list() {
        const body = await api.get(LIST_PATH);
        return (body && body.data) || [];
      },
    };

    return {
      tasks, blueprints, statusText, statusState,
      runs, runsError, activeRun, activeRunProgress,
      expandedRunId, runDetail, runDetailError, runDetailLoading, runOutputs,
      sandboxOpen, sandboxTitle, sandboxError, paramsHidden, fParams, sandbox,
      sandboxesEnabled, sandboxesList, sandboxNameFor,
      remindersEnabled, activityRows, activityBusy, loadReminders, cancelActivity,
      schedOpen, schedTask, schedExisting, schedError, schedForm, schedFor,
      openSchedule, closeSchedule, saveSchedule, deleteSchedule, runScheduleNow,
      bindings, monitors, bindingsFor, monitorsFor, WEBHOOK_EVENTS, MONITOR_KINDS,
      webhookOpen, webhookTask, webhookError, webhookForm,
      openWebhook, closeWebhook, saveWebhook, deleteBinding,
      monitorOpen, monitorTask, monitorError, monitorForm,
      openMonitor, closeMonitor, saveMonitor, deleteMonitor,
      loadAll, loadRuns, isInvalid, descFor, runTask, editBlueprint, openSandbox, closeSandbox,
      onBlueprintChange, saveTask, deleteTask, toggleRun, deleteRun, openActiveInEditor, dismissActiveRun, fmtRunDate,
    };
  },
};

function mountTasksView() {
  mountApp("#view-tasks", TasksView);
}

window.addEventListener("app-shell-mounted", mountTasksView);
mountTasksView();
