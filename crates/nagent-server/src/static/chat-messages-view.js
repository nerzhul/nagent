import { computed, watch, nextTick, ref, onMounted, onBeforeUnmount } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, safeHttpsUrl } from "/static/vue-support.js";
import { isWired, markWired } from "/static/wired.js";
import { store } from "/static/store.js";
import { scrollMessagesToBottom, bubbleElFor } from "/static/chat/messages.js";
import {
  Markdown,
  ReasoningDetails,
  ToolsFooter,
  ToolCard,
  ApprovalCard,
  MessageActions,
  EditMessageForm,
  LinkPreviewCard,
} from "/static/vue-components.js";
import { AttachmentsTray } from "/static/composer-attachments-view.js";
import {
  describeTool,
  parseWeatherPayload,
  buildWeatherCard,
  buildEditCard,
} from "/static/chat/tools.js";
import { renderStoryPreviewCard } from "/static/chat/slash.js";
import { toolIcon, toolIconSvg, detectWeatherMode, formatToolDuration } from "/static/chat/text.js";

let hostEl = null;
let savedVoiceGraph = null;
const streamEl = ref(null);
const copiedId = ref("");
const copiedOk = ref("");
let copiedTimer = null;

function bubbleClass(m) {
  const cls = ["chat-message", `chat-${m.role}`];
  if (m.role === "assistant") cls.push("chat-message--markdown");
  if (m.attachments?.length) cls.push("chat-message--has-attachments");
  return cls.join(" ");
}

function toolEntries(m) {
  const calls = Array.isArray(m.tool_calls) ? m.tool_calls : [];
  const results = m.tool_results || {};
  return calls.map((tc) => {
    const id = tc.id || "";
    const name = tc.function?.name || "tool";
    let args = {};
    try { args = JSON.parse(tc.function?.arguments || "{}"); } catch (_e) { args = {}; }
    const r = results[id] || null;
    const decision = (r && r.decision) || null;
    let state = "pending";
    if (r) {
      if (r.needs_approval && !decision) state = "needs-approval";
      else if (decision === "deny") state = "denied";
      else if (decision === "always") state = "approved-always";
      else if (decision === "permanent") state = "approved-permanent";
      else if (decision === "dropped") state = "dropped";
      else state = r.ok ? "approved" : "errored";
    }
    return {
      id,
      name,
      args,
      state,
      caption: describeTool(name, args, r ? r.summary : undefined),
      result: r ? String(r.content ?? "") : "…",
      icon: toolIcon(name),
      needsApproval: !!(r && r.needs_approval),
      decision,
      prompt: (r && r.prompt) || null,
      duration: r && typeof r.duration_ms === "number" ? formatToolDuration(r.duration_ms) : null,
    };
  });
}

function decisionResult(name, kind) {
  if (kind === "allow") return { text: "✓ Action approved", cls: "chat-approval-card__result--allow" };
  if (kind === "always") return { text: `✓ Always allow \`${name}\` for this session`, cls: "chat-approval-card__result--always" };
  if (kind === "permanent") return { text: `✓ Always allow \`${name}\` — revocable in Settings → Tools`, cls: "chat-approval-card__result--forever" };
  return { text: "✕ Action denied", cls: "chat-approval-card__result--deny" };
}

function hasBlocks(m) {
  return Array.isArray(m.blocks) && m.blocks.length > 0;
}

function blockText(b) {
  return typeof b?.payload === "string" ? b.payload : "";
}

function toolCardFor(m, b) {
  const id = b?.payload && typeof b.payload === "object"
    ? (b.payload.tool_call_id || "")
    : "";
  const entry = id ? toolEntries(m).find((e) => e.id === id) : null;
  if (entry) {
    return { ...entry, iconSvg: toolIconSvg(entry.name) };
  }
  return {
    id,
    name: "tool",
    args: {},
    state: "pending",
    caption: "",
    result: "",
    icon: toolIcon(""),
    iconSvg: null,
    duration: null,
  };
}

function approvalCards(m) {
  return toolEntries(m)
    .filter((e) => e.needsApproval)
    .map((e) => {
      const decided = e.decision ? decisionResult(e.name, e.decision) : null;
      return {
        toolCallId: e.id,
        toolName: e.name,
        prompt: e.prompt,
        args: e.args,
        state: decided ? "decided" : "pending",
        resultText: decided ? decided.text : "",
        resultClass: decided ? decided.cls : "",
      };
    });
}

function weatherWidgets(m) {
  const out = [];
  for (const e of toolEntries(m)) {
    if (e.name === "get_weather" && e.state === "approved") {
      const data = parseWeatherPayload(e.result);
      if (data) out.push({ data, mode: detectWeatherMode(data) });
    }
  }
  return out;
}

function todoWidgets(m) {
  const out = [];
  for (const e of toolEntries(m)) {
    if (e.name === "todo_write" && e.state === "approved") {
      try {
        const parsed = JSON.parse(e.result);
        const data = parsed && parsed.data;
        if (data && Array.isArray(data.items) && data.items.length > 0) {
          out.push({ data });
        }
      } catch (_e) {}
    }
  }
  return out;
}

function storyPreviews(m) {
  const out = [];
  for (const e of toolEntries(m)) {
    if (e.name === "shortcut_create_story" && e.state === "approved") {
      try {
        const parsed = JSON.parse(e.result);
        if (parsed && parsed.data && parsed.data.preview === true) out.push(parsed.data);
      } catch (_e) {   }
    }
  }
  return out;
}

function editWidgets(m) {
  const out = [];
  for (const e of toolEntries(m)) {
    if (e.name === "local_edit_file" && e.state === "approved") {
      try {
        const parsed = JSON.parse(e.result);
        const data = parsed && parsed.data;
        if (data && typeof data === "object") out.push({ args: e.args, data });
      } catch (_e) {}
    }
  }
  return out;
}

const TodoCard = {
  props: { data: { type: Object, required: true } },
  template: `
    <div class="chat-todo-card">
      <div class="chat-todo-card-head">{{ data.progress || "Todo" }}</div>
      <ul class="chat-todo-card-list">
        <li v-for="(item, i) in data.items" :key="i" class="chat-todo-card-item"
            :class="{ 'is-done': item.status === 'completed', 'is-active': item.status === 'in_progress' }">
          <span class="chat-todo-card-glyph">{{ item.status === "completed" ? "✓" : item.status === "in_progress" ? "▶" : "·" }}</span>
          <span>{{ item.content }}</span>
        </li>
      </ul>
    </div>`,
};

const WeatherCard = {
  props: {
    data: { type: Object, required: true },
    mode: { type: String, default: "current" },
  },
  mounted() {
    const card = buildWeatherCard(this.data, this.mode);
    if (card) this.$el.appendChild(card);
  },
  template: `<div class="chat-weather-card-host"></div>`,
};

const StoryPreviewCard = {
  props: {
    data: { type: Object, required: true },
  },
  mounted() {
    renderStoryPreviewCard(this.$el, this.data);
  },
  template: `<div class="story-preview-host"></div>`,
};

const EditCard = {
  props: {
    args: { type: Object, default: () => ({}) },
    data: { type: Object, required: true },
  },
  mounted() {
    const card = buildEditCard(this.args, this.data);
    if (card) this.$el.appendChild(card);
  },
  template: `<div class="chat-edit-card-host"></div>`,
};

function onHostClick(e) {
  const btn = e.target.closest("[data-action]");
  if (!btn) return;
  const bubble = btn.closest(".chat-message");
  const messageId = bubble ? bubble.getAttribute("data-message-id") : null;
  if (!messageId) return;
  e.stopPropagation();
  document.dispatchEvent(new CustomEvent("nagent:message-action", {
    detail: { action: btn.dataset.action, messageId },
  }));
}

function onCopied(e) {
  const { messageId, ok } = e.detail || {};
  if (!messageId) return;
  copiedId.value = messageId;
  copiedOk.value = ok ? "ok" : "fail";
  if (copiedTimer) clearTimeout(copiedTimer);
  copiedTimer = setTimeout(() => {
    copiedId.value = "";
    copiedOk.value = "";
    copiedTimer = null;
  }, 1400);
}

const MessagesView = {
  components: {
    Markdown,
    ReasoningDetails,
    ToolsFooter,
    ToolCard,
    ApprovalCard,
    MessageActions,
    EditMessageForm,
    LinkPreviewCard,
    AttachmentsTray,
    WeatherCard,
    TodoCard,
    StoryPreviewCard,
    EditCard,
  },
  setup() {
    const viewMessages = computed(() => store.chat.messages.filter((m) => {
      if (m.role === "tool") return false;
      if (m.role === "assistant"
          && !(m.content || "").trim()
          && !(m.tool_calls && m.tool_calls.length)) return false;
      return true;
    }));
    const streaming = computed(() => store.chat.streaming);
    const pinnedOpen = ref(true);
    const pinnedMessages = computed(() => {
      const pins = Array.isArray(store.chat.pinned) ? store.chat.pinned : [];
      const out = [];
      for (const id of pins) {
        const m = viewMessages.value.find((v) => v.id === id);
        if (!m) continue;
        const raw = (m.content || "").replace(/\s+/g, " ").trim();
        out.push({
          id,
          role: m.role,
          preview: raw.length > 120 ? `${raw.slice(0, 120)}…` : raw || "(no text)",
        });
      }
      return out;
    });
    function jumpToMessage(id) {
      const el = bubbleElFor(id);
      if (el) el.scrollIntoView({ block: "center", behavior: "smooth" });
    }
    function togglePin(id) {
      document.dispatchEvent(new CustomEvent("nagent:message-action", {
        detail: { action: "pin", messageId: id },
      }));
    }
    const lastAssistantId = computed(() => {
      for (let i = viewMessages.value.length - 1; i >= 0; i -= 1) {
        if (viewMessages.value[i].role === "assistant") return viewMessages.value[i].id;
      }
      return null;
    });
    const lastUserId = computed(() => {
      for (let i = viewMessages.value.length - 1; i >= 0; i -= 1) {
        if (viewMessages.value[i].role === "user") return viewMessages.value[i].id;
      }
      return null;
    });
    const isLastUser = (m) => m.id === lastUserId.value;
    const pauseTitle = () => store.chat.pauseReason || "Awaiting approval";
    watch(
      () => [store.chat.rev, store.chat.messages.length, store.chat.streaming],
      () => {
        nextTick(() => {
          if (hostEl && savedVoiceGraph && savedVoiceGraph.isConnected) {
            hostEl.appendChild(savedVoiceGraph);
          }
          if (hostEl) scrollMessagesToBottom();
        });
      },
      { deep: false },
    );
    watch(
      () => store.chat.paused,
      (v) => {
        const root = document.getElementById("chat-root");
        if (!root) return;
        if (v) root.dataset.paused = "true";
        else delete root.dataset.paused;
      },
      { immediate: true },
    );
    onMounted(() => {
      document.addEventListener("nagent:message-copied", onCopied);
    });
    onBeforeUnmount(() => {
      document.removeEventListener("nagent:message-copied", onCopied);
    });
    return {
      viewMessages,
      streaming,
      bubbleClass,
      streamEl,
      store,
      safeHttpsUrl,
      copiedId,
      copiedOk,
      toolEntries,
      hasBlocks,
      blockText,
      toolCardFor,
      approvalCards,
      weatherWidgets,
      todoWidgets,
      storyPreviews,
      editWidgets,
      isLastUser,
      lastAssistantId,
      pauseTitle,
      pinnedOpen,
      pinnedMessages,
      jumpToMessage,
      togglePin,
    };
  },
  template: `
    <div v-if="pinnedMessages.length" class="chat-pinned-section">
      <button type="button" class="chat-pinned-toggle" :aria-expanded="pinnedOpen ? 'true' : 'false'"
              @click="pinnedOpen = !pinnedOpen">
        <span class="chat-pinned-star" aria-hidden="true">★</span>
        Pinned ({{ pinnedMessages.length }})
        <span class="chat-pinned-chev" :class="{ 'chat-pinned-chev--open': pinnedOpen }">›</span>
      </button>
      <ul v-show="pinnedOpen" class="chat-pinned-list">
        <li v-for="p in pinnedMessages" :key="p.id" class="chat-pinned-item">
          <button type="button" class="chat-pinned-jump" :title="p.preview"
                  @click="jumpToMessage(p.id)">
            <span class="chat-pinned-role">{{ p.role === "user" ? "You" : "Assistant" }}</span>
            <span class="chat-pinned-preview">{{ p.preview }}</span>
          </button>
          <button type="button" class="chat-pinned-unpin" aria-label="Unpin this message"
                  title="Unpin" @click="togglePin(p.id)">×</button>
        </li>
      </ul>
    </div>
    <div v-for="m in viewMessages" :key="m.id"
         :class="[bubbleClass(m), m.role === 'user' && isLastUser(m) && store.chat.paused ? 'chat-message--paused' : '']"
         :data-session-id="m.sessionId || null"
         :data-message-id="m.id"
         :data-version="m.version != null ? String(m.version) : null"
         :data-model="m.role === 'assistant' && m.model ? m.model : null">
      <EditMessageForm v-if="m.editing" :message-id="m.id" :initial="m.content || ''" :error="m.editError || ''" />
      <template v-else>
        <div v-if="m.role === 'assistant' && hasBlocks(m)" class="turn-blocks">
          <template v-for="(b, bi) in m.blocks" :key="'b' + bi">
            <ReasoningDetails v-if="b.kind === 'reasoning'"
                              :text="blockText(b)" :duration-ms="null" />
            <Markdown v-else-if="b.kind === 'text'" :source="blockText(b)" />
            <ToolCard v-else-if="b.kind === 'tool'" :card="toolCardFor(m, b)" />
          </template>
        </div>
        <template v-else>
          <ReasoningDetails v-if="m.role === 'assistant' && m.reasoning"
                            :text="m.reasoning" :duration-ms="m.reasoningMs ?? null" />
          <Markdown v-if="m.role === 'assistant'" :source="m.content || ''" />
          <template v-else>{{ m.content }}</template>
        </template>
        <AttachmentsTray v-if="m.attachments?.length" :attachments="m.attachments" />
        <span v-if="m.role === 'user' && isLastUser(m) && store.chat.paused"
              class="chat-message-paused-pill"
              :title="pauseTitle()">⏸ Awaiting approval</span>
        <LinkPreviewCard v-if="m.role === 'user' && m.linkPreview"
                         :preview="m.linkPreview"
                         :url="safeHttpsUrl(m.linkPreview.final_url || m.linkPreview.url) || ''" />
        <template v-if="m.role === 'assistant'">
          <div v-if="m.citations && m.citations.length" class="chat-citations">
            <a v-for="(c, i) in m.citations" :key="c.url" :href="c.url" target="_blank"
               rel="noopener noreferrer" class="chat-citation">[{{ i + 1 }}] {{ c.title }}</a>
          </div>
          <ToolsFooter v-if="!hasBlocks(m) && toolEntries(m).length > 0" :entries="toolEntries(m)" />
          <ApprovalCard v-for="c in approvalCards(m)" :key="c.toolCallId" v-bind="c" />
          <WeatherCard v-for="(w, i) in weatherWidgets(m)" :key="'w' + i" :data="w.data" :mode="w.mode" />
          <TodoCard v-for="(w, i) in todoWidgets(m)" :key="'todo' + i" :data="w.data" />
          <StoryPreviewCard v-for="(s, i) in storyPreviews(m)" :key="'s' + i" :data="s" />
          <EditCard v-for="(w, i) in editWidgets(m)" :key="'e' + i" :args="w.args" :data="w.data" />
        </template>
        <MessageActions v-if="m.role !== 'notice'" :role="m.role" :message-id="m.id"
                        :can-regenerate="m.id === lastAssistantId && !streaming"
                        :replay-visible="store.chat.replayVisible !== false"
                        :replaying="store.chat.replaying === m.id"
                        :pinned="store.chat.pinned.includes(m.id)"
                        :copied="copiedId === m.id ? copiedOk : ''" />
      </template>
    </div>
    <div v-if="streaming" :key="streaming.id" ref="streamEl"
         class="chat-message chat-assistant chat-message--markdown chat-message--streaming"
         :data-message-id="streaming.id"
         :data-session-id="streaming.sessionId || null"
         :data-model="streaming.model || null"></div>`,
};

export const chatMessagesView = {
  streamEl: () => streamEl.value,
  host: () => hostEl,
};

function mountMessagesView() {
  const el = document.getElementById("chat-messages");
  if (!el || el.__vue_app__) return;
  savedVoiceGraph = el.querySelector(".voice-graph--inline");
  hostEl = el;
  if (!isWired(hostEl)) {
    markWired(hostEl);
    hostEl.addEventListener("click", onHostClick);
  }
  mountApp(el, MessagesView);
  if (savedVoiceGraph && !savedVoiceGraph.isConnected) el.appendChild(savedVoiceGraph);
}

window.addEventListener("app-shell-mounted", mountMessagesView);
mountMessagesView();
