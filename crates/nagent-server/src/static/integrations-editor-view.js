import { reactive, ref, nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

// Per-host probe result sinks, registered by the ProbeResults component and
// pushed to by integrations.js. A module-level WeakMap keeps the registry
// alive across shell re-clones without a window bridge.
const probeResults = new WeakMap();

export function pushProbeResults(hostEl, data) {
  probeResults.get(hostEl)?.set(data);
}

// Stable export integrations.js drives the editor drawer through; the
// implementation is recreated by setup() on every mount.
let impl = null;

export const integrationEditor = {
  open: (opts) => impl?.open(opts),
  prefill: (svc) => impl?.prefill(svc),
  setLoading: (v) => impl?.setLoading(v),
  getForm: () => impl?.getForm(),
  afterRender: (cb) => impl?.afterRender(cb),
};

const ProbeResults = {
  props: ["hostEl"],
  setup(props) {
    const items = ref([]);
    const emptyText = ref("");
    const pickHandler = ref(null);
    probeResults.set(props.hostEl, {
      set(data) {
        items.value = Array.isArray(data && data.items) ? data.items : [];
        emptyText.value = (data && data.emptyText) || "";
        pickHandler.value = (data && data.onPick) || null;
      },
    });
    function pick(href) {
      if (pickHandler.value) pickHandler.value(href);
    }
    return { items, emptyText, pick };
  },
  template: `
    <p v-if="!items.length" class="chat-integration-probe-empty">{{ emptyText }}</p>
    <ul v-else class="chat-integration-probe-list">
      <li v-for="(it, i) in items" :key="i" class="chat-integration-probe-item">
        <span class="chat-integration-probe-name">{{ it.name }}</span>
        <code v-if="it.href" class="chat-integration-probe-href">{{ it.href }}</code>
        <code v-if="it.meta" class="chat-integration-probe-href">{{ it.meta }}</code>
        <button v-if="it.pickable" type="button" class="primary" @click="pick(it.href)">Use this</button>
      </li>
    </ul>`,
};

export function mountProbeResults(el) {
  return mountApp(el, ProbeResults, { hostEl: el });
}

function inputType(kind) {
  if (kind === "password") return "password";
  if (kind === "url") return "url";
  if (kind === "number") return "number";
  return "text";
}

const IntegrationEditor = {
  setup() {
    const formEl = ref(null);
    const title = ref("");
    const subtitle = ref("");
    const docsUrl = ref("");
    const loading = ref(false);
    const configured = ref(false);
    const submitLabel = ref("Save");
    const fields = ref([]);
    const values = reactive({});

    function placeholderFor(f) {
      if (f.kind === "password" && f.filled && !f.value) {
        return "••• already saved — leave empty to keep";
      }
      return f.placeholder || null;
    }

    function onClose() {
      document.dispatchEvent(new CustomEvent("nagent:integration-close"));
    }

    function onRemove() {
      document.dispatchEvent(new CustomEvent("nagent:integration-remove"));
    }

    function onSubmit() {
      document.dispatchEvent(new CustomEvent("nagent:integration-submit", {
        detail: { form: formEl.value },
      }));
    }

    impl = {
      open(opts) {
        title.value = opts.title || "";
        subtitle.value = opts.subtitle || "";
        docsUrl.value = opts.docsUrl || "";
        configured.value = Boolean(opts.configured);
        submitLabel.value = opts.submitLabel || "Save";
        loading.value = Boolean(opts.loading);
        fields.value = Array.isArray(opts.fields) ? opts.fields : [];
        for (const k of Object.keys(values)) delete values[k];
        Object.assign(values, opts.values || {});
        return nextTick();
      },
      prefill(svc) {
        for (const f of svc.fields || []) {
          if (f.kind === "checkbox") values[f.key] = f.value === "true" ? "true" : "false";
          else if (typeof f.value === "string") values[f.key] = f.value;
        }
        return nextTick();
      },
      setLoading(v) {
        loading.value = Boolean(v);
      },
      getForm() {
        return formEl.value;
      },
      afterRender(cb) {
        return nextTick(cb);
      },
    };

    return {
      formEl, title, subtitle, docsUrl, loading, configured, submitLabel, fields, values,
      inputType, placeholderFor, onClose, onRemove, onSubmit,
    };
  },
};

function mountIntegrationEditor() {
  mountApp("#integration-editor-host", IntegrationEditor);
}

window.addEventListener("app-shell-mounted", mountIntegrationEditor);
mountIntegrationEditor();
