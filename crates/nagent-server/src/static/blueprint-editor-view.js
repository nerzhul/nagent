import { reactive, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useStatus } from "/static/vue-support.js";
import { ModelCombo } from "/static/chat-model-combo.js";

const editorState = reactive({
  paletteGroups: [],
  title: "",
});

const bpStatus = useStatus("bp-editor-status", { mode: "data" });

const BpPalette = {
  setup() {
    function onAdd(type) {
      document.dispatchEvent(
        new CustomEvent("nagent:bp-add-node", { detail: { type } }),
      );
    }
    return { paletteGroups: computed(() => editorState.paletteGroups), onAdd };
  },
};

const BpStatus = {
  setup() {
    return {};
  },
};

const BpTitle = {
  setup() {
    return { bpTitle: computed(() => editorState.title) };
  },
};

const inspectorState = reactive({ model: null, empty: "" });

const BpInspector = {
  components: {},
  setup() {
    function num(v) {
      const t = String(v).trim();
      return t === "" ? "" : Number(t);
    }
    function onInput(f, ev) {
      const v = f.type === "number" ? num(ev.target.value) : ev.target.value;
      f.value = v;
      inspectorState.model?.onField?.(f.key, v);
    }
    function onChange(f, ev) {
      f.value = ev.target.value;
      inspectorState.model?.onField?.(f.key, ev.target.value);
    }
    function onModelPick(f, v) {
      f.value = v;
      inspectorState.model?.onField?.(f.key, v);
    }
    function onReasoningPick(f, fullId, lvl) {
      f.reasoningLevel = lvl;
      inspectorState.model?.onField?.("reasoning_level", lvl === "auto" ? undefined : lvl);
    }
    function reasoningMap(f) {
      const map = {};
      if (f.value) map[f.value] = f.reasoningLevel || "auto";
      return map;
    }
    const hasModelCombo = computed(() => !!ModelCombo);
    const modelWarning = (f) => {
      const v = String(f.value || "");
      if (!v || v.includes("/")) return "";
      const groups = f.groups || [];
      if (groups.some((g) => g.scope === "internal")) return "";
      if (groups.some((g) => (g.models || []).some((m) => m.id === v))) return "";
      return "None of your providers listed here offers `" + v + "` — a bare model id is resolved against your enabled per-user providers; pick `provider/model` from the list, or add a provider that serves it.";
    };
    return { inspectorState, onInput, onChange, onModelPick, onReasoningPick, reasoningMap, hasModelCombo, modelWarning };
  },
  template: `
    <div class="bp-inspector-inner">
      <p v-if="!inspectorState.model" class="bp-inspector-empty">{{ inspectorState.empty }}</p>
      <template v-else>
        <h3>{{ inspectorState.model.title }}</h3>
        <label v-for="f in inspectorState.model.fields" :key="f.key" class="tasks-field bp-inspector-field">
          <span>{{ f.label }}</span>
          <textarea v-if="f.type === 'textarea'" :id="f.id || null" :rows="f.rows || 4" :spellcheck="f.spellcheck ?? true" :value="f.value" @input="onInput(f, $event)"></textarea>
          <template v-else-if="f.type === 'model'">
            <ModelCombo v-if="hasModelCombo" id-prefix="bp-model" :groups="f.groups" :value="f.value"
                        :reasoning-levels="reasoningMap(f)"
                        @change="onModelPick(f, $event)"
                        @reasoning-change="(id, lvl) => onReasoningPick(f, id, lvl)" />
            <select v-else data-combo-skip :value="f.value" @change="onChange(f, $event)">
              <option v-for="o in f.options" :key="o.value" :value="o.value">{{ o.label }}</option>
            </select>
            <p v-if="modelWarning(f)" class="bp-model-warning" role="status">{{ modelWarning(f) }}</p>
          </template>
          <select v-else-if="f.type === 'select'" data-combo-skip :value="f.value" @change="onChange(f, $event)">
            <option v-for="o in f.options" :key="o.value" :value="o.value">{{ o.label }}</option>
          </select>
          <template v-else-if="f.type === 'locked'">
            <input type="text" disabled class="bp-locked-input" :value="f.value">
            <p v-if="f.hint" class="bp-field-hint">{{ f.hint }}</p>
          </template>
          <input v-else :type="f.type === 'number' ? 'number' : 'text'" :step="f.type === 'number' ? 'any' : null" :placeholder="f.placeholder || null" autocomplete="off" :value="f.value" @input="onInput(f, $event)">
        </label>
        <div v-if="inspectorState.model.ports && inspectorState.model.ports.length" class="tasks-placeholders">
          <span>Connected ports:</span>
          <span class="tasks-placeholder-chips">
            <code v-for="p in inspectorState.model.ports" :key="p" class="tasks-var-chip">{{ p }}</code>
          </span>
        </div>
        <button v-if="inspectorState.model.canDelete" type="button" class="ghost danger" @click="inspectorState.model.onDelete()">Delete node</button>
      </template>
    </div>`,
};

export const bpInspector = {
  setModel(m) {
    inspectorState.model = m || null;
    inspectorState.empty = (m && m.empty) || "";
  },
};

export const bpEditorView = {
  setPalette(groups) {
    editorState.paletteGroups = groups;
  },
  setStatus(text, state) {
    bpStatus.set(text || "", state || "");
  },
  setTitle(t) {
    editorState.title = t || "";
  },
};

function mountBpEditorView() {
  mountApp("#bp-palette", BpPalette);
  mountApp("#bp-editor-status", BpStatus);
  mountApp("#bp-editor-title", BpTitle);

  BpInspector.components = { ModelCombo };
  mountApp("#bp-inspector", BpInspector);
}

window.addEventListener("app-shell-mounted", mountBpEditorView);
mountBpEditorView();
