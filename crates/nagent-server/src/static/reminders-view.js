import { ref, onMounted, onBeforeUnmount } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, formatDateTime } from "/static/vue-support.js";
import { PageHeader } from "/static/vue-components.js";
import { feature, subscribeFeatures } from "/static/chat/features.js";
import { mode } from "/static/mode.js";

const RemindersView = {
  components: { PageHeader },
  setup() {
    const api = useApi();
    const tabVisible = ref(mode.current() === "reminders");
    const rows = ref([]);
    const busy = ref(null);
    const statusText = ref("");
    const statusState = ref("");

    function setStatus(message, state) {
      statusText.value = message || "";
      statusState.value = state || "";
    }

    async function loadReminders() {
      if (!feature("reminders")) {
        rows.value = [];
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
        rows.value = [...reminderRows, ...timerRows].sort((a, b) =>
          String(a.fire_at).localeCompare(String(b.fire_at)),
        );
        setStatus("", "");
      } catch (err) {
        setStatus(`Could not load reminders: ${err.message}`, "error");
      }
    }

    async function cancel(row) {
      if (!row) return;
      busy.value = row.id;
      try {
        const path = row.kind === "timer"
          ? `/api/timers/${row.id}/cancel`
          : `/api/reminders/${row.id}/cancel`;
        await api.post(path, {});
        await loadReminders();
        document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
      } catch (err) {
        setStatus(`Could not cancel: ${err.data?.error || err.message}`, "error");
      } finally {
        busy.value = null;
      }
    }

    function fmtWhen(iso) {
      return formatDateTime(iso);
    }

    document.addEventListener("modechange", (e) => {
      tabVisible.value = !!(e.detail && e.detail.mode === "reminders");
      if (tabVisible.value) loadReminders();
    });

    document.addEventListener("nagent:activity-changed", () => {
      if (tabVisible.value) loadReminders();
    });

    subscribeFeatures((f) => {
      const on = Boolean(f && f.reminders);
      mode.setRemindersEnabled(on);
      if (on) loadReminders();
      else rows.value = [];
    });
    mode.setRemindersEnabled(feature("reminders"));

    const AUTO_REFRESH_MS = 2 * 60 * 1000;
    let autoRefreshTimer = null;
    onMounted(() => {
      autoRefreshTimer = setInterval(() => {
        if (tabVisible.value) loadReminders();
      }, AUTO_REFRESH_MS);
    });
    onBeforeUnmount(() => {
      if (autoRefreshTimer) clearInterval(autoRefreshTimer);
    });

    if (tabVisible.value) loadReminders();

    return { rows, busy, statusText, statusState, loadReminders, cancel, fmtWhen };
  },
};

function mountRemindersView() {
  mountApp("#view-reminders", RemindersView);
}

window.addEventListener("app-shell-mounted", mountRemindersView);
mountRemindersView();
