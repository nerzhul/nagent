import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, isAuthenticated } from "/static/vue-support.js";
import { integrations } from "/static/integrations.js";

const SettingsIntegrationsList = {
  setup() {
    const authed = ref(isAuthenticated());
    const services = ref(null);

    async function load() {
      authed.value = isAuthenticated();
      if (!authed.value) {
        services.value = null;
        return;
      }
      try {
        const resp = await fetch("/api/integrations", {
          credentials: "same-origin",
          cache: "no-store",
        });
        if (resp.status === 401) {
          services.value = null;
          authed.value = false;
          return;
        }
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const body = await resp.json();
        services.value = body.data || [];
      } catch (e) {
        console.warn("integrations list failed:", e);
      }
    }

    function openEditor(svc) {
      integrations.openEditor(svc);
    }

    function pollAuth() {
      let attempts = 0;
      const tick = () => {
        attempts += 1;
        const now = isAuthenticated();
        if (now !== authed.value) load();
        if (attempts < 30) setTimeout(tick, 1000);
      };
      tick();
    }

    load();
    pollAuth();
    document.addEventListener("integrationsupdated", load);

    return { authed, services, openEditor };
  },
};

function mountSettingsIntegrations() {
  mountApp("#settings-integrations-list", SettingsIntegrationsList);
}

window.addEventListener("app-shell-mounted", mountSettingsIntegrations);
mountSettingsIntegrations();
