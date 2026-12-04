import { reactive, ref, nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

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

    window.__nagentIntegrationEditor = {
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
