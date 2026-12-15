import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, isAuthenticated } from "/static/vue-support.js";

const ActivityPanel = {
  setup() {
    const loading = ref(true);
    const rows = ref([]);
    const error = ref(null);
    const busy = ref(null);

    async function load() {
      if (!isAuthenticated()) {
        rows.value = [];
        loading.value = false;
        return;
      }
      loading.value = rows.value.length === 0;
      try {
        const [reminders, timers] = await Promise.all([
          window.nagentApi?.get?.("/api/reminders"),
          window.nagentApi?.get?.("/api/timers"),
        ]);
        const reminderRows = (Array.isArray(reminders?.data) ? reminders.data : []).map((r) => ({
          kind: "reminder",
          id: r.id,
          message: r.message,
          fire_at: r.fire_at,
          status: r.status,
        }));
        const timerRows = (Array.isArray(timers?.data) ? timers.data : []).map((r) => ({
          kind: "timer",
          id: r.id,
          message: r.message,
          fire_at: r.fire_at,
          status: "pending",
        }));
        rows.value = [...reminderRows, ...timerRows].sort((a, b) =>
          String(a.fire_at).localeCompare(String(b.fire_at)),
        );
        error.value = null;
      } catch (e) {
        error.value = e?.message || "Could not load reminders.";
      } finally {
        loading.value = false;
      }
    }

    async function cancel(row) {
      busy.value = row.id;
      try {
        const path = row.kind === "timer"
          ? `/api/timers/${row.id}/cancel`
          : `/api/reminders/${row.id}/cancel`;
        await window.nagentApi?.post?.(path, {});
        await load();
        document.dispatchEvent(new CustomEvent("nagent:activity-changed"));
      } catch (e) {
        error.value = e?.message || "Cancel failed.";
      } finally {
        busy.value = null;
      }
    }

    function formatWhen(iso) {
      if (!iso) return "";
      const d = new Date(iso);
      if (Number.isNaN(d.getTime())) return iso;
      return d.toLocaleString([], {
        year: "numeric",
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      });
    }

    document.addEventListener("draweropen", (e) => {
      if (e?.detail?.name === "activity") load();
    });
    document.addEventListener("nagent:activity-changed", () => load());

    load();

    return { loading, rows, error, busy, cancel, formatWhen };
  },
};

function mountActivityPanel() {
  mountApp("#chat-activity-list", ActivityPanel);
}

window.addEventListener("app-shell-mounted", mountActivityPanel);
mountActivityPanel();