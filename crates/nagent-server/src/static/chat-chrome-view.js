import { computed, watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { store } from "/static/store.js";

const ChatStatus = {
  setup() {
    watch(() => store.chat.statusClass, (cls) => {
      const host = document.getElementById("chat-status");
      if (host) host.className = cls || "status idle";
    }, { immediate: true });
    return { statusText: computed(() => store.chat.statusText) };
  },
  template: `{{ statusText }}`,
};

function mountChatChrome() {
  mountApp("#chat-status", ChatStatus);
}

window.addEventListener("app-shell-mounted", mountChatChrome);
mountChatChrome();
