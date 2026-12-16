import { ref, computed, reactive, watch, nextTick, onMounted, onBeforeUnmount } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { isWired, markWired } from "/static/wired.js";
import {
  slashState,
  updateSlash,
  slashKeydown,
  applySlashMatch,
  closeSlashMenu,
} from "/static/chat/slash.js";
import {
  mentionState,
  updateMentions,
  mentionKeydown,
  applyMentionMatch,
  closeMentionMenu,
  parseMentions,
  stripMention,
} from "/static/chat/mentions.js";
import {
  outbox,
  enqueueMessage,
  removeFromOutbox,
  startEdit,
  cancelEdit,
  saveEdit,
} from "/static/chat/queue.js";
import { getReasoningLevel, setReasoningLevel } from "/static/chat/reasoning-prefs.js";
import { resolveReasoningOptions, reasoningCapsFor } from "/static/chat/reasoning-caps.js";
import { store } from "/static/store.js";

const REASONING_LABELS = {
  off: "Off",
  auto: "Auto",
  low: "Low",
  medium: "Medium",
  high: "High",
};

const SlashMenu = {
  props: ["state"],
  emits: ["pick"],
  template: `
    <Teleport to="body">
      <ul v-if="state.open" class="slash-menu" role="listbox">
        <li v-for="(p, i) in state.matches" :key="p.name" role="option"
            :data-index="i" :aria-selected="i === state.activeIndex ? 'true' : 'false'"
            @mousedown.prevent="$emit('pick', p)">
          <code>/{{ p.name }}</code>
          <span>{{ p.blueprint ? 'runs blueprint ' + p.blueprint : '' }}</span>
        </li>
      </ul>
    </Teleport>`,
};

const MentionMenu = {
  props: ["state"],
  emits: ["pick"],
  template: `
    <Teleport to="body">
      <ul v-if="state.open" class="mention-menu" role="listbox">
        <li v-for="(k, i) in state.matches" :key="k.kind" role="option"
            :data-index="i" :aria-selected="i === state.activeIndex ? 'true' : 'false'"
            @mousedown.prevent="$emit('pick', k)">
          <code>{{ k.label }}</code>
          <span>{{ k.hint }}</span>
        </li>
      </ul>
    </Teleport>`,
};

const ComposerView = {
  components: { SlashMenu, MentionMenu },
  setup() {
    const text = ref("");
    const streamingUi = ref(false);
    const inputRef = ref(null);

    const onStreamState = (e) => {
      streamingUi.value = !!e.detail?.streaming;
    };
    const onSetText = (e) => {
      text.value = e.detail?.text ?? "";
    };
    const onBlur = () => setTimeout(() => {
      closeSlashMenu();
      closeMentionMenu();
    }, 150);
    const onModeChange = () => {
      closeSlashMenu();
      closeMentionMenu();
    };

    onMounted(() => {
      window.addEventListener("chat-stream-state", onStreamState);
      document.addEventListener("nagent:composer-set-text", onSetText);
      document.addEventListener("modechange", onModeChange);
      inputRef.value?.addEventListener("blur", onBlur);
    });
    onBeforeUnmount(() => {
      window.removeEventListener("chat-stream-state", onStreamState);
      document.removeEventListener("nagent:composer-set-text", onSetText);
      document.removeEventListener("modechange", onModeChange);
      inputRef.value?.removeEventListener("blur", onBlur);
    });

    const positionMenu = (menu, input) => {
      if (!menu || !input) return;
      const rect = input.getBoundingClientRect();
      const mRect = menu.getBoundingClientRect();
      const gap = 4;
      const margin = 8;
      let top = rect.bottom + gap;
      if (top + mRect.height > window.innerHeight - margin) {
        const above = rect.top - gap - mRect.height;
        top = above >= margin
          ? above
          : Math.max(margin, window.innerHeight - mRect.height - margin);
      }
      let left = rect.left;
      if (left + mRect.width > window.innerWidth - margin) {
        left = Math.max(margin, window.innerWidth - mRect.width - margin);
      }
      menu.style.left = `${left}px`;
      menu.style.top = `${top}px`;
    };

    watch(() => slashState.open, (open) => {
      if (!open) return;
      nextTick(() => {
        positionMenu(document.querySelector(".slash-menu"), inputRef.value);
      });
    });

    watch(() => mentionState.open, (open) => {
      if (!open) return;
      nextTick(() => {
        positionMenu(document.querySelector(".mention-menu"), inputRef.value);
      });
    });

    const mentionChips = computed(() => parseMentions(text.value));
    const removeMentionChip = (i) => {
      const chips = parseMentions(text.value);
      const m = chips[i];
      if (!m) return;
      text.value = stripMention(text.value, m);
    };
    const onMentionPick = (k) => applyMentionMatch(k);

    const send = () => {
      const t = text.value;
      if (!t.trim()) return;
      text.value = "";
      if (queuing.value) {
        enqueueMessage(t);
        return;
      }
      document.dispatchEvent(new CustomEvent("nagent:composer-send", {
        detail: { text: t },
      }));
    };
    const stop = () => {
      document.dispatchEvent(new CustomEvent("nagent:composer-stop"));
    };
    const onKey = (e) => {
      if (mentionKeydown(e)) return;
      if (slashKeydown(e)) return;
      if (e.key === "Enter"
          && !e.shiftKey && !e.ctrlKey && !e.metaKey
          && !e.isComposing) {
        e.preventDefault();
        send();
      } else if (e.key === "Escape" && streamingUi.value) {
        e.preventDefault();
        stop();
      }
    };
    const onInput = () => {
      if (inputRef.value) {
        updateSlash(inputRef.value);
        updateMentions(inputRef.value);
      }
    };
    const onPick = (p) => applySlashMatch(p);
    const dropQueued = (id) => removeFromOutbox(id);
    const editDraft = reactive({});
    const startEditItem = async (id) => {
      const item = outbox.items.find((i) => i.id === id);
      if (!item) return;
      editDraft[id] = item.text;
      startEdit(id);
      await nextTick();
      const el = document.getElementById(`chat-outbox-edit-${id}`);
      if (el) {
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }
    };
    const cancelEditItem = (id) => {
      cancelEdit(id);
      delete editDraft[id];
    };
    const saveEditItem = (id) => {
      const status = saveEdit(id, editDraft[id] ?? "");
      delete editDraft[id];
      if (status === "race") {
        window.nagentUi?.n("That queued message was already sent.", "info");
      }
    };
    const queuing = computed(() => streamingUi.value || store.chat.paused);

    const reasoningLevel = ref(getReasoningLevel());
    const onReasoningChange = () => setReasoningLevel(reasoningLevel.value);

    const selectedModel = ref("");
    const capsVersion = ref(0);
    const syncSelectedModel = () => {
      const el = document.getElementById("chat-model");
      selectedModel.value = el ? el.value : "";
    };
    const onCapsUpdated = () => {
      capsVersion.value += 1;
      syncSelectedModel();
    };
    const onModelSelected = () => syncSelectedModel();
    const reasoningLabel = (lvl) => REASONING_LABELS[lvl] || lvl;
    const reasoningView = computed(() => {
      void capsVersion.value;
      return resolveReasoningOptions(
        reasoningCapsFor(selectedModel.value),
        reasoningLevel.value,
      );
    });

    onMounted(() => {
      syncSelectedModel();
      document.getElementById("chat-model")
        ?.addEventListener("change", onModelSelected);
      document.addEventListener("nagent:model-selected", onModelSelected);
      document.addEventListener("nagent:reasoning-caps-updated", onCapsUpdated);
    });
    onBeforeUnmount(() => {
      document.getElementById("chat-model")
        ?.removeEventListener("change", onModelSelected);
      document.removeEventListener("nagent:model-selected", onModelSelected);
      document.removeEventListener("nagent:reasoning-caps-updated", onCapsUpdated);
    });

    return {
      text, streamingUi, inputRef, outbox, queuing,
      slashState, send, stop, onKey, onInput, onPick, dropQueued,
      editDraft, startEditItem, cancelEditItem, saveEditItem,
      reasoningLevel, onReasoningChange, reasoningView, reasoningLabel,
      mentionState, mentionChips, removeMentionChip,
      onMentionPick,
    };
  },
  template: `
    <div id="chat-outbox" class="chat-outbox" v-if="outbox.items.length">
      <div class="chat-outbox__head">
        {{ outbox.items.length }} queued — sending after this turn ends
      </div>
      <ul class="chat-outbox__list">
        <li v-for="item in outbox.items" :key="item.id"
            class="chat-outbox__item" :class="{ 'chat-outbox__item--editing': item.editing }">
          <template v-if="item.editing">
            <textarea :id="\`chat-outbox-edit-\${item.id}\`" class="chat-outbox__edit-input"
                      v-model="editDraft[item.id]" rows="2"
                      aria-label="Edit queued message"
                      @keydown.enter.exact.prevent="saveEditItem(item.id)"
                      @keydown.esc.prevent="cancelEditItem(item.id)"></textarea>
            <button type="button" class="chat-outbox__edit"
                    aria-label="Save queued message"
                    title="Save (Enter)"
                    @click="saveEditItem(item.id)">✓</button>
            <button type="button" class="chat-outbox__drop"
                    aria-label="Cancel editing queued message"
                    title="Cancel (Esc)"
                    @click="cancelEditItem(item.id)">✕</button>
          </template>
          <template v-else>
            <span class="chat-outbox__text">{{ item.text }}</span>
            <button type="button" class="chat-outbox__edit"
                    :data-outbox-id="item.id"
                    aria-label="Edit queued message"
                    title="Edit before it is sent"
                    @click="startEditItem(item.id)">✎</button>
            <button type="button" class="chat-outbox__drop"
                    :data-outbox-id="item.id"
                    aria-label="Remove queued message"
                    title="Remove from the queue"
                    @click="dropQueued(item.id)">✕</button>
          </template>
        </li>
      </ul>
    </div>
    <ul v-if="mentionChips.length" class="chat-mention-chips"
        aria-label="@-mentions in this message">
      <li v-for="(m, i) in mentionChips" :key="\`\${m.kind}-\${m.start}\`"
          class="chat-mention-chip">
        <span class="chat-mention-chip-kind" :data-kind="m.kind">{{ m.kind }}</span>
        <span class="chat-mention-chip-ref">{{ m.reference || 'current diff' }}</span>
        <button type="button" class="chat-mention-chip-remove"
                :aria-label="'Remove @' + m.kind + ' mention'"
                title="Remove mention"
                @click="removeMentionChip(i)">×</button>
      </li>
    </ul>
    <textarea id="chat-input" ref="inputRef" v-model="text" rows="1"
              placeholder="Message… (Enter to send, @ to mention, Ctrl+Enter for newline)"
              title="Enter sends the message. @ opens the mention menu (file, folder, url, diff, doc). Ctrl+Enter or Shift+Enter inserts a newline. Ctrl+Shift+D toggles voice recording."
              autocomplete="off"
              @keydown="onKey" @input="onInput"></textarea>
    <button id="chat-attach-btn" type="button" class="chat-attach-btn"
            aria-label="Attach a document"
            title="Attach a document (PDF, TXT, MD, or LOG)"
            hidden>
      <svg class="chat-attach-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
        <path fill="currentColor" d="M16.5 6v11.5c0 2.21-1.79 4-4 4s-4-1.79-4-4V5c0-1.38 1.12-2.5 2.5-2.5s2.5 1.12 2.5 2.5v10.5c0 .55-.45 1-1 1s-1-.45-1-1V6H10v9.5c0 1.38 1.12 2.5 2.5 2.5s2.5-1.12 2.5-2.5V5c0-2.21-1.79-4-4-4S7 2.79 7 5v12.5c0 3.04 2.46 5.5 5.5 5.5s5.5-2.46 5.5-5.5V6h-1.5z"/>
      </svg>
    </button>
    <input id="chat-attach-input" type="file"
           accept=".pdf,.txt,.md,.log" multiple hidden>
    <div class="chat-model" id="chat-model-wrap">
      <span class="chat-model-label">Model</span>
      <select id="chat-model" hidden data-combo-skip></select>
      <div id="chat-model-combo"></div>
    </div>
    <div class="chat-model" id="chat-reasoning-wrap">
      <span class="chat-model-label">Think</span>
      <select id="chat-reasoning" v-model="reasoningLevel" @change="onReasoningChange"
              title="How much the model reasons before answering — Auto follows the provider default"
              aria-label="Reasoning effort">
        <option v-for="lvl in reasoningView.options" :key="lvl" :value="lvl">{{ reasoningLabel(lvl) }}</option>
      </select>
      <span v-if="reasoningView.dropped" class="chat-reasoning-warn" role="status"
            title="The selected model cannot honour this reasoning level — it will be ignored for this turn">!</span>
    </div>
    <button id="chat-location-pill" type="button" class="chat-location-pill"
            hidden aria-label="Share your approximate location with the LLM">
      <svg class="chat-location-pill-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
        <path fill="currentColor" d="M12 2C8.13 2 5 5.13 5 8.5c0 5.25 7 13.5 7 13.5s7-8.25 7-13.5C19 5.13 15.87 2 12 2zm0 9.5a2.5 2.5 0 1 1 0-5 2.5 2.5 0 0 1 0 5z"/>
      </svg>
    </button>
    <button id="chat-record-btn" type="button" data-state="idle"
            aria-label="Start voice recording (Ctrl+Shift+D)"
            title="Start voice recording (Ctrl+Shift+D)">
      <svg class="chat-record-icon-mic" viewBox="0 0 24 24" width="20" height="20" aria-hidden="true">
        <path d="M12 14a3 3 0 0 0 3-3V6a3 3 0 0 0-6 0v5a3 3 0 0 0 3 3z" fill="currentColor"/>
        <path d="M17 11a5 5 0 0 1-10 0H5.5a6.5 6.5 0 0 0 5.75 6.46V20h-3a.75.75 0 0 0 0 1.5h7.5a.75.75 0 0 0 0-1.5h-3v-2.54A6.5 6.5 0 0 0 18.5 11H17z" fill="currentColor"/>
      </svg>
      <svg class="chat-record-icon-stop" viewBox="0 0 24 24" width="18" height="18" aria-hidden="true">
        <rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/>
      </svg>
    </button>
    <button id="chat-send" type="submit" aria-label="Send message"
            :title="queuing ? 'Queue this message for after the current turn' : 'Send message'">
      <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true">
        <path d="M3.4 20.4l17.5-7.5a.5.5 0 0 0 0-.92L3.4 4.6a.5.5 0 0 0-.7.6L4.8 11l10.2 1a.5.5 0 0 1 0 .99L4.8 14l-2.1 5.8a.5.5 0 0 0 .7.6z"
              fill="currentColor"/>
      </svg>
    </button>
    <button id="chat-stop" type="button" :hidden="!streamingUi" aria-label="Stop generating" @click="stop">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor"/>
      </svg>
    </button>
    <SlashMenu :state="slashState" @pick="onPick" />
    <MentionMenu :state="mentionState" @pick="onMentionPick" />`,
};

let hostEl = null;

function onSubmit(e) {
  e.preventDefault();
  const input = hostEl ? hostEl.querySelector("#chat-input") : null;
  const t = input ? input.value : "";
  if (!t.trim()) return;
  document.dispatchEvent(new CustomEvent("nagent:composer-send", {
    detail: { text: t },
  }));
  document.dispatchEvent(new CustomEvent("nagent:composer-set-text", { detail: { text: "" } }));
}

function mountComposerView() {
  const el = document.getElementById("chat-form");
  if (!el || el.__vue_app__) return;
  hostEl = el;
  if (!isWired(hostEl)) {
    markWired(hostEl);
    hostEl.addEventListener("submit", onSubmit);
  }
  mountApp(el, ComposerView);

  window.dispatchEvent(new CustomEvent("nagent:composer-mounted"));
}

window.addEventListener("app-shell-mounted", mountComposerView);
mountComposerView();
