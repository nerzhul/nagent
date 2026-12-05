import { reactive, computed, watch, getCurrentInstance } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const chromeState = reactive({
  statusText: "idle",
  statusClass: "status idle",
  agentsVisible: false,
  agentsNames: "",
});

window.__nagentChatChrome = {
  setStatus(text, cls) {
    chromeState.statusText = text || "";
    if (cls) chromeState.statusClass = cls;
  },
  setAgents(names) {
    const list = Array.isArray(names) ? names : [];
    chromeState.agentsNames = list.join(", ");
    chromeState.agentsVisible = list.length > 0;
  },
};

const ChatStatus = {
  setup() {
    const host = getCurrentInstance().proxy.$el;
    watch(() => chromeState.statusClass, (cls) => {
      host.className = cls || "status idle";
    }, { immediate: true });
    return { statusText: computed(() => chromeState.statusText) };
  },
  template: `{{ statusText }}`,
};

const AgentsBanner = {
  setup() {
    const host = getCurrentInstance().proxy.$el;
    watch(() => chromeState.agentsVisible, (v) => {
      host.hidden = !v;
    }, { immediate: true });
    return { agentsNames: computed(() => chromeState.agentsNames) };
  },
  template: `Agents available: <strong id="chat-agents-banner-names">{{ agentsNames }}</strong> — ask the model to fetch a URL.`,
};

function mountChatChrome() {
  mountApp("#chat-status", ChatStatus);
  mountApp("#chat-agents-banner", AgentsBanner);
}

window.addEventListener("app-shell-mounted", mountChatChrome);
mountChatChrome();
