import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { getActiveId, loadSessions, sortedSessions } from "/static/chat-sessions.js";

const SessionList = {
  setup() {
    // Initialize from the last renderSessionList() snapshot (or straight
    // from localStorage): the boot-time push can fire before this mount
    // exists, and an empty initial ref would leave the sidebar blank
    // until the first new/delete.
    const snap = window.__nagentSessionListSnapshot;
    const sessions = ref(snap && Array.isArray(snap.sessions)
      ? snap.sessions
      : sortedSessions(loadSessions()));
    const activeId = ref((snap && snap.active) || getActiveId() || "");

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
