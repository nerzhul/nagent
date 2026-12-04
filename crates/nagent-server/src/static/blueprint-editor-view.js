import { reactive, computed, watch, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const editorState = reactive({
  paletteGroups: [],
  status: "",
  statusState: "",
  title: "",
});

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
    onMounted(() => {
      watch(
        () => [editorState.status, editorState.statusState],
        ([text, state]) => {
          const el = document.getElementById("bp-editor-status");
          if (el) el.dataset.state = state || "";
          void text;
        },
        { immediate: true },
      );
    });
    return { bpStatus: computed(() => editorState.status) };
  },
};

const BpTitle = {
  setup() {
    return { bpTitle: computed(() => editorState.title) };
  },
};

window.__nagentBpEditorView = {
  setPalette(groups) {
    editorState.paletteGroups = groups;
  },
  setStatus(text, state) {
    editorState.status = text || "";
    editorState.statusState = state || "";
  },
  setTitle(t) {
    editorState.title = t || "";
  },
};

function mountBpEditorView() {
  mountApp("#bp-palette", BpPalette);
  mountApp("#bp-editor-status", BpStatus);
  mountApp("#bp-editor-title", BpTitle);
}

window.addEventListener("app-shell-mounted", mountBpEditorView);
mountBpEditorView();
