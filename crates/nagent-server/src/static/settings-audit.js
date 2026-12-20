import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, isAuthenticated, formatDateTime } from "/static/vue-support.js";

const AuditSettings = {
  setup() {
    const api = useApi();
    const authed = ref(isAuthenticated());
    const activeTab = ref("overview");
    const overview = ref(null);
    const authEvents = ref(null);
    const webhookEvents = ref(null);
    const runs = ref(null);
    const approvals = ref(null);
    const banner = ref("");
    const loading = ref(false);

    async function loadOverview() {
      authed.value = isAuthenticated();
      if (!authed.value) {
        overview.value = null;
        return;
      }
      loading.value = true;
      banner.value = "";
      try {
        overview.value = await api.get("/api/audit?limit=10");
      } catch (e) {
        if (e.status === 401) {
          authed.value = false;
          return;
        }
        banner.value = e.message || "Failed to load the audit overview.";
      } finally {
        loading.value = false;
      }
    }

    async function loadList(path, into) {
      authed.value = isAuthenticated();
      if (!authed.value) {
        into.value = null;
        return;
      }
      loading.value = true;
      banner.value = "";
      try {
        const body = await api.get(path);
        into.value = body.data || [];
      } catch (e) {
        if (e.status === 401) {
          authed.value = false;
          return;
        }
        banner.value = e.message || "Failed to load audit data.";
      } finally {
        loading.value = false;
      }
    }

    function selectTab(tab) {
      activeTab.value = tab;
      if (tab === "overview") loadOverview();
      else if (tab === "auth") loadList("/api/audit/auth-events?limit=50", authEvents);
      else if (tab === "webhooks") loadList("/api/audit/webhook-events?limit=50", webhookEvents);
      else if (tab === "runs") loadList("/api/audit/runs?limit=50", runs);
      else if (tab === "approvals") loadList("/api/audit/approvals?limit=50", approvals);
    }

    loadOverview();

    return {
      authed,
      activeTab,
      overview,
      authEvents,
      webhookEvents,
      runs,
      approvals,
      banner,
      loading,
      selectTab,
      formatDateTime,
    };
  },
};

function mountAuditSettings() {
  mountApp("#settings-audit", AuditSettings);
}

window.addEventListener("app-shell-mounted", mountAuditSettings);
mountAuditSettings();