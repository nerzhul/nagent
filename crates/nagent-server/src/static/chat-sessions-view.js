import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const SessionList = {
  setup() {
    const sessions = ref([]);
    const activeId = ref("");

    function setSessions(list, active) {
      sessions.value = Array.isArray(list) ? list : [];
      activeId.value = active || "";
    }

    function onSwitch(s) {
      document.dispatchEvent(new CustomEvent("nagent:session-switch", { detail: { id: s.id } }));
    }

    function onDelete(s) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-delete", { detail: { id: s.id, title: s.title || "" } }),
      );
    }

    window.__nagentSessionList = { setSessions };

    return { sessions, activeId, onSwitch, onDelete };
  },
};

function mountSessionList() {
  mountApp("#chat-sessions", SessionList);
}

window.addEventListener("app-shell-mounted", mountSessionList);
mountSessionList();
