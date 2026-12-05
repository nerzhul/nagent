import { reactive, computed } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useStatus } from "/static/vue-support.js";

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

window.__nagentBpEditorView = {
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
}

window.addEventListener("app-shell-mounted", mountBpEditorView);
mountBpEditorView();
