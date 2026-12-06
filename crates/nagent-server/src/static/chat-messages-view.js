import { computed, watch, nextTick, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { store } from "/static/store.js";
import { Markdown } from "/static/vue-components.js";

// 6c-2: `#chat-messages` is a keyed `v-for` over `store.chat.messages`.
// The mount root keeps its id / class / aria-live (mountApp replaces
// only the innerHTML); the inline voice-graph section is captured
// before mount and re-appended after every render so it stays the
// last child (its AudioCapture reference survives). The streaming
// assistant reply is a separate imperative island (`store.chat.streaming`
// + `ref="streamEl"`): per-token writes go to that element only, and
// the final render swaps it for a committed bubble through the vdom
// once. Bubble decorations (action buttons, tool entries, approval
// cards, widgets) stay imperative for 6c-3 — after every render the
// view calls `window.__nagentChatMessages.onSync`, which the render
// module wires to its idempotent DOM-sync pass.

let hostEl = null;
let savedVoiceGraph = null;
const streamEl = ref(null);

function bubbleClass(m) {
  const cls = ["chat-message", `chat-${m.role}`];
  if (m.role === "assistant") cls.push("chat-message--markdown");
  if (m.attachments?.length) cls.push("chat-message--has-attachments");
  return cls.join(" ");
}

const MessagesView = {
  components: { Markdown },
  setup() {
    const viewMessages = computed(() => store.chat.messages.filter((m) => {
      if (m.role === "tool") return false;
      if (m.role === "assistant"
          && !(m.content || "").trim()
          && !(m.tool_calls && m.tool_calls.length)) return false;
      return true;
    }));
    const streaming = computed(() => store.chat.streaming);
    watch(
      () => [store.chat.rev, store.chat.messages.length, store.chat.streaming],
      () => {
        nextTick(() => {
          if (hostEl && savedVoiceGraph && savedVoiceGraph.isConnected) {
            hostEl.appendChild(savedVoiceGraph);
          }
          if (hostEl) hostEl.scrollTop = hostEl.scrollHeight;
          window.__nagentChatMessages?.onSync?.();
        });
      },
      { deep: false },
    );
    return { viewMessages, streaming, bubbleClass, streamEl };
  },
  template: `
    <div v-for="m in viewMessages" :key="m.id" :class="bubbleClass(m)"
         :data-session-id="m.sessionId || null"
         :data-message-id="m.id"
         :data-version="m.version != null ? String(m.version) : null"
         :data-model="m.role === 'assistant' && m.model ? m.model : null">
      <div v-if="m.editing" class="chat-message__edit-host"></div>
      <Markdown v-else-if="m.role === 'assistant'" :source="m.content || ''" />
      <template v-else>{{ m.content }}</template>
    </div>
    <div v-if="streaming" :key="streaming.id" ref="streamEl"
         class="chat-message chat-assistant chat-message--markdown chat-message--streaming"
         :data-message-id="streaming.id"
         :data-session-id="streaming.sessionId || null"
         :data-model="streaming.model || null"></div>`,
};

window.__nagentChatMessages = {
  streamEl: () => streamEl.value,
  host: () => hostEl,
  onSync: null,
};

function mountMessagesView() {
  const el = document.getElementById("chat-messages");
  if (!el || el.__vue_app__) return;
  savedVoiceGraph = el.querySelector(".voice-graph--inline");
  hostEl = el;
  mountApp(el, MessagesView);
  if (savedVoiceGraph && !savedVoiceGraph.isConnected) el.appendChild(savedVoiceGraph);
}

window.addEventListener("app-shell-mounted", mountMessagesView);
mountMessagesView();
