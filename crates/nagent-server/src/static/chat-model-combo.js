import { ref, computed, nextTick, watch, onMounted, onUnmounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { t, onLangChange } from "/static/i18n.js";
import { mode } from "/static/mode.js";
import { getReasoningLevelFor, setReasoningLevelFor } from "/static/chat/reasoning-prefs.js";
import { resolveReasoningOptions } from "/static/chat/reasoning-caps.js";
import { nagentFeatures } from "/static/chat/features.js";

export const ModelCombo = {
  props: ["select", "groups", "value", "idPrefix", "chatChrome", "reasoningLevels"],
  emits: ["change", "reasoning-change"],
  template: `
    <button type="button" ref="btn" :id="prefix + '-btn'" class="chat-model-btn"
            aria-haspopup="listbox" :aria-expanded="open ? 'true' : 'false'"
            @click.stop="toggle">{{ label }}</button>
    <div v-if="open" ref="dropdown" :id="prefix + '-dropdown'" class="chat-model-dropdown">
      <input :id="prefix + '-filter'" ref="filter" type="text" :placeholder="tr('chat.model.filterPlaceholder')"
             autocomplete="off" :spellcheck="false" v-model="query"
             @keydown.esc.stop="closeFocus">
      <ul :id="prefix + '-options'" class="chat-model-options" role="listbox">
        <template v-for="g in filteredGroups" :key="g.key">
          <li class="chat-model-group" :class="'chat-model-group--' + g.scope"
              :data-group="g.key">{{ g.label }}</li>
          <template v-for="m in g.items" :key="m.fullId">
            <li class="chat-model-option"
                :class="{ 'chat-model-option--selected': m.fullId === selected }"
                :data-full-id="m.fullId" :data-group="g.key" :data-provider="g.key"
                :data-provider-label="g.label" role="option"
                @click="pick(m.fullId)">
              <span class="chat-model-option-name">{{ displayName(m) }}</span>
              <span v-if="m.preview" class="chat-model-badge">{{ tr('chat.model.previewBadge') }}</span>
              <span v-if="levelLabel(m)" class="chat-model-option-level">{{ levelLabel(m) }}</span>
              <button v-if="hasReasoning(m)" type="button" class="chat-model-option-chevron"
                      :aria-label="tr('chat.model.reasoningMenuAria', { model: displayName(m) })"
                      :aria-expanded="levelsOpen === m.fullId ? 'true' : 'false'"
                      @click.stop="toggleLevels(m.fullId)">›</button>
            </li>
            <li v-if="levelsOpen === m.fullId" class="chat-model-levels">
              <button v-for="lvl in levelOptions(m)" :key="lvl" type="button"
                      class="chat-model-level"
                      :class="{ 'chat-model-level--active': currentLevel(m) === lvl }"
                      @click.stop="pickLevel(m.fullId, lvl)">{{ reasoningLabel(lvl) }}<span
                      v-if="lvl === defaultLevel()"
                      class="chat-model-level-default">{{ tr('chat.reasoning.defaultBadge') }}</span></button>
            </li>
          </template>
        </template>
      </ul>
      <button v-if="chatChrome" type="button" class="chat-model-more" @click.stop="openMoreModels">{{ tr('chat.model.moreModels') }}</button>
      <div v-if="chatChrome && selectedProviderLabel" class="chat-model-footer">{{ tr('chat.model.managedBy', { provider: selectedProviderLabel }) }}</div>
    </div>`,
  setup(props, { emit }) {
    const select = props.select || { value: "", options: [], dispatchEvent() {} };
    const prefix = computed(() => props.idPrefix || "chat-model");
    const groups = ref([]);
    const selected = ref(select.value || props.value || "");
    const open = ref(false);
    const query = ref("");
    const levelsOpen = ref("");
    const levelsVersion = ref(0);
    const langVersion = ref(0);
    const btn = ref(null);
    const dropdown = ref(null);
    const filter = ref(null);

    onLangChange(() => { langVersion.value += 1; });

    const tr = (key, vars) => {
      void langVersion.value;
      return t(key, vars);
    };

    watch(() => props.groups, (raw) => { if (raw) setGroups(raw); }, { immediate: true });
    watch(() => props.value, (v) => { if (!props.select) selected.value = v || ""; });

    const label = computed(() => {
      const v = selected.value || select.value;
      if (!v) return "(no models)";
      for (const g of groups.value) {
        const m = g.items.find((m) => m.fullId === v);
        if (m) return m.name || m.id;
      }
      const opt = Array.from(select.options).find((o) => o.value === v);
      if (opt) return opt.textContent;
      return v;
    });

    const selectedProviderLabel = computed(() => {
      const v = selected.value || select.value;
      for (const g of groups.value) {
        if (g.items.some((m) => m.fullId === v)) return g.label;
      }
      return "";
    });

    const filteredGroups = computed(() => {
      const q = query.value.trim().toLowerCase();
      return groups.value
        .map((g) => {
          const items = q
            ? g.items.filter((m) =>
                `${m.id} ${m.name} ${g.key} ${g.label}`.toLowerCase().includes(q))
            : g.items;
          return { ...g, items };
        })
        .filter((g) => g.items.length > 0);
    });

    function setGroups(rawGroups) {
      groups.value = (rawGroups || []).map((g) => ({
        key: g.provider || "internal",
        scope: g.scope || "custom",
        label: g.label || g.provider || "internal",
        items: (g.models || []).map((m) => ({
          id: m.id || "(unnamed)",
          fullId: m.full_id || m.id || "",
          name: (m.capabilities && typeof m.capabilities.name === "string" && m.capabilities.name) || "",
          preview: Boolean(m.capabilities && m.capabilities.preview),
          reasoning: Boolean(m.capabilities && m.capabilities.reasoning),
          reasoningLevels: m.reasoning && Array.isArray(m.reasoning.levels)
            ? m.reasoning.levels
            : null,
        })),
      }));
      selected.value = select.value || props.value || "";
    }
    function sync() {
      selected.value = select.value || props.value || "";
    }
    function close() {
      open.value = false;
      levelsOpen.value = "";
    }
    function toggle() {
      if (open.value) {
        close();
        return;
      }
      query.value = "";
      open.value = true;
      nextTick(() => filter.value?.focus());
    }
    function pick(fullId) {
      select.value = fullId;
      selected.value = fullId;
      close();
      select.dispatchEvent(new Event("change"));
      emit("change", fullId);
    }
    function displayName(m) {
      return m.name || m.id;
    }
    function hasReasoning(m) {
      return m.reasoningLevels !== null || m.reasoning;
    }
    function currentLevel(m) {
      if (props.reasoningLevels) return props.reasoningLevels[m.fullId] || "auto";
      void levelsVersion.value;
      return getReasoningLevelFor(m.fullId);
    }
    function levelOptions(m) {
      return resolveReasoningOptions(m.reasoningLevels, currentLevel(m)).options;
    }
    function levelLabel(m) {
      const lvl = currentLevel(m);
      return lvl === "auto" ? "" : reasoningLabel(lvl);
    }
    function reasoningLabel(lvl) {
      return tr(`chat.reasoning.${lvl}`);
    }
    function defaultLevel() {
      return nagentFeatures?.llm_reasoning?.default || "auto";
    }
    function toggleLevels(fullId) {
      levelsOpen.value = levelsOpen.value === fullId ? "" : fullId;
    }
    function pickLevel(fullId, lvl) {
      if (props.reasoningLevels) {
        emit("reasoning-change", fullId, lvl);
      } else {
        setReasoningLevelFor(fullId, lvl);
        levelsVersion.value += 1;
      }
      pick(fullId);
    }
    function openMoreModels() {
      close();
      const settingsBtn = document.getElementById("mode-settings-btn");
      if (settingsBtn) settingsBtn.click();
      mode.showSettingsSection("llm");
    }
    function closeFocus() {
      close();
      btn.value?.focus();
    }
    function onDocClick(ev) {
      if (!open.value) return;
      if (btn.value && btn.value.contains(ev.target)) return;
      if (dropdown.value && dropdown.value.contains(ev.target)) return;
      close();
    }
    function onDocKey(ev) {
      if (ev.key === "Escape" && open.value) closeFocus();
    }

    onMounted(() => {
      window.addEventListener("click", onDocClick);
      window.addEventListener("keydown", onDocKey);
    });
    onUnmounted(() => {
      window.removeEventListener("click", onDocClick);
      window.removeEventListener("keydown", onDocKey);
    });

    return {
      prefix, groups, selected, open, query, levelsOpen, btn, dropdown, filter,
      label, selectedProviderLabel, filteredGroups, setGroups, sync, toggle, pick,
      close, closeFocus, tr, displayName, hasReasoning, currentLevel, levelOptions,
      levelLabel, reasoningLabel, defaultLevel, toggleLevels, pickLevel, openMoreModels,
    };
  },
};

let comboApi = null;

const ChatModelCombo = {
  components: { ModelCombo },
  props: ["select"],
  template: `<ModelCombo ref="combo" id-prefix="chat-model" :select="select" :chat-chrome="true" />`,
  setup() {
    const combo = ref(null);
    function setGroups(raw) { combo.value?.setGroups(raw); }
    function sync() { combo.value?.sync(); }
    function close() { combo.value?.close(); }
    comboApi = { setGroups, sync, close };
    return { combo };
  },
};

export function getModelCombo() {
  return comboApi;
}

function mountModelCombo() {
  const select = document.getElementById("chat-model");
  if (!select) return;

  const form = document.getElementById("chat-form");
  if (form && !form.__vue_app__) return;
  mountApp("#chat-model-combo", ChatModelCombo, { select });
}

export function syncModelButton() {
  comboApi?.sync();
}

window.addEventListener("app-shell-mounted", mountModelCombo);
window.addEventListener("nagent:composer-mounted", mountModelCombo);
mountModelCombo();
