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

const AgentsBanner = {
  setup() {
    watch(() => store.chat.agentsVisible, (v) => {
      const host = document.getElementById("chat-agents-banner");
      if (host) host.hidden = !v;
    }, { immediate: true });
    return { agentsNames: computed(() => store.chat.agentsNames) };
  },
  template: `Agents available: <strong id="chat-agents-banner-names">{{ agentsNames }}</strong> — ask the model to fetch a URL.`,
};

function mountChatChrome() {
  mountApp("#chat-status", ChatStatus);
  mountApp("#chat-agents-banner", AgentsBanner);
}

window.addEventListener("app-shell-mounted", mountChatChrome);
mountChatChrome();
