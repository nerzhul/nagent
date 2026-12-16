import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, isAuthenticated } from "/static/vue-support.js";
import { integrations } from "/static/integrations.js";

const ChatIntegrationsDrawer = {
  setup() {
    const services = ref(null);
    const agents = ref([]);

    async function fetchAgents() {
      try {
        const resp = await fetch("/v1/agents", {
          cache: "no-store",
          credentials: "same-origin",
        });
        if (resp.status === 404) return [];
        if (!resp.ok) throw new Error(`/v1/agents returned ${resp.status}`);
        const body = await resp.json();
        const arr = Array.isArray(body?.data) ? body.data : [];
        return arr.filter((a) => a && typeof a.name === "string");
      } catch (e) {
        console.warn("agents list failed:", e);
        return [];
      }
    }

    async function load(detail) {
      if (!isAuthenticated()) {
        services.value = null;
        agents.value = [];
        return;
      }
      if (detail && Array.isArray(detail.services)) {
        services.value = detail.services;
      } else {
        try {
          const resp = await fetch("/api/integrations", {
            credentials: "same-origin",
            cache: "no-store",
          });
          if (resp.status === 401) {
            services.value = null;
            return;
          }
          if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
          const body = await resp.json();
          services.value = body.data || [];
        } catch (e) {
          console.warn("integrations list failed:", e);
          return;
        }
      }
      agents.value = await fetchAgents();
    }

    function openEditor(svc) {
      integrations.openEditor(svc);
    }

    document.addEventListener("integrations-refresh", (e) => load(e.detail || {}));
    document.addEventListener("integrationsupdated", () => {
      integrations.renderList();
    });

    load({});

    return { services, agents, openEditor };
  },
};

function mountChatIntegrationsDrawer() {
  mountApp("#chat-integrations-list", ChatIntegrationsDrawer);
}

window.addEventListener("app-shell-mounted", mountChatIntegrationsDrawer);
mountChatIntegrationsDrawer();
