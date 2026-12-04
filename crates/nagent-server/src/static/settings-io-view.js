import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const SettingsIo = {
  setup() {
    const status = ref("");

    function onExport() {
      document.dispatchEvent(new CustomEvent("nagent:settings-io-export"));
    }

    function onImport() {
      document.dispatchEvent(new CustomEvent("nagent:settings-io-import"));
    }

    window.__nagentSettingsIo = {
      setStatus(text) {
        status.value = text || "";
      },
    };

    return { status, onExport, onImport };
  },
};

function mountSettingsIo() {
  mountApp("#settings-llm .settings-io", SettingsIo);
}

window.addEventListener("app-shell-mounted", mountSettingsIo);
mountSettingsIo();
