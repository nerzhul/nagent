import { ref, computed, nextTick, watch, onMounted, onUnmounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

export const ModelCombo = {
  props: ["select", "groups", "value", "idPrefix"],
  emits: ["change"],
  template: `
    <button type="button" ref="btn" :id="prefix + '-btn'" class="chat-model-btn"
            aria-haspopup="listbox" :aria-expanded="open ? 'true' : 'false'"
            @click.stop="toggle">{{ label }}</button>
    <div v-if="open" ref="dropdown" :id="prefix + '-dropdown'" class="chat-model-dropdown">
      <input :id="prefix + '-filter'" ref="filter" type="text" placeholder="Filter models…"
             autocomplete="off" :spellcheck="false" v-model="query"
             @keydown.esc.stop="closeFocus">
      <ul :id="prefix + '-options'" class="chat-model-options" role="listbox">
        <template v-for="g in filteredGroups" :key="g.key">
          <li class="chat-model-group" :class="'chat-model-group--' + g.scope"
              :data-group="g.key">{{ g.label }}</li>
          <li v-for="m in g.items" :key="m.fullId" class="chat-model-option"
              :class="{ 'chat-model-option--selected': m.fullId === selected }"
              :data-full-id="m.fullId" :data-group="g.key" :data-provider="g.key"
              :data-provider-label="g.label" role="option"
              @click="pick(m.fullId)">{{ m.id }}</li>
        </template>
      </ul>
    </div>`,
  setup(props, { emit }) {
    const select = props.select || { value: "", options: [], dispatchEvent() {} };
    const prefix = computed(() => props.idPrefix || "chat-model");
    const groups = ref([]);
    const selected = ref(select.value || props.value || "");
    const open = ref(false);
    const query = ref("");
    const btn = ref(null);
    const dropdown = ref(null);
    const filter = ref(null);

    watch(() => props.groups, (raw) => { if (raw) setGroups(raw); }, { immediate: true });
    watch(() => props.value, (v) => { if (!props.select) selected.value = v || ""; });

    const label = computed(() => {
      const v = selected.value || select.value;
      if (!v) return "(no models)";
      const opt = Array.from(select.options).find((o) => o.value === v);
      if (opt) return opt.textContent;
      for (const g of groups.value) {
        const m = g.items.find((m) => m.fullId === v);
        if (m) return m.id;
      }
      return v;
    });

    const filteredGroups = computed(() => {
      const q = query.value.trim().toLowerCase();
      return groups.value
        .map((g) => {
          const items = q
            ? g.items.filter((m) =>
                `${m.id} ${g.key} ${g.label}`.toLowerCase().includes(q))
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
        })),
      }));
      selected.value = select.value || props.value || "";
    }
    function sync() {
      selected.value = select.value || props.value || "";
    }
    function close() {
      open.value = false;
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

    return { prefix, groups, selected, open, query, btn, dropdown, filter, label, filteredGroups, setGroups, sync, toggle, pick, close, closeFocus };
  },
};

// Module-level handle on the mounted combo's API; chat.js drives the
// composer combo through getModelCombo() instead of a window bridge.
let comboApi = null;

const ChatModelCombo = {
  components: { ModelCombo },
  props: ["select"],
  template: `<ModelCombo ref="combo" id-prefix="chat-model" :select="select" />`,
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
