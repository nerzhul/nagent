import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, isAuthenticated } from "/static/vue-support.js";

function formatDate(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleDateString();
}

const ToolsSettings = {
  setup() {
    const api = useApi();
    const authed = ref(isAuthenticated());
    const rows = ref(null);
    const banner = ref("");
    const busy = ref("");

    async function load() {
      authed.value = isAuthenticated();
      if (!authed.value) {
        rows.value = [];
        return;
      }
      try {
        const body = await api.get("/api/tool-permissions");
        rows.value = body.data || [];
      } catch (e) {
        if (e.status === 404 || e.status === 401) {
          rows.value = null;
          return;
        }
        banner.value = e.message || "Failed to load permanently allowed tools.";
        rows.value = [];
      }
    }

    async function revoke(toolName) {
      busy.value = toolName;
      banner.value = "";
      try {
        await api.del(`/api/tool-permissions/${encodeURIComponent(toolName)}`);
        rows.value = (rows.value || []).filter((r) => r.tool_name !== toolName);
      } catch (e) {
        banner.value = e.message || `Failed to revoke ${toolName}.`;
      } finally {
        busy.value = "";
      }
    }

    load();
    return { authed, rows, banner, busy, revoke, formatDate };
  },
};

function mountToolsSettings() {
  mountApp("#settings-tools", ToolsSettings);
}

window.addEventListener("app-shell-mounted", mountToolsSettings);
mountToolsSettings();
