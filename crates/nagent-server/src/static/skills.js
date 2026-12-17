import { reactive, ref, computed, watch } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, isAuthenticated } from "/static/vue-support.js";
import { ensureHighlight } from "/static/vendor-lazy.js";

function escapeHtml(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

const SkillsSettings = {
  setup() {
    const api = useApi();
    const authed = ref(isAuthenticated());
    const skills = ref([]);
    const loaded = ref(false);
    const editing = ref("");
    const busy = ref(false);
    const status = ref("");
    const statusError = ref(false);
    const highlightEl = ref(null);
    const hljsReady = ref(typeof window.hljs !== "undefined");
    const form = reactive({
      name: "",
      description: "",
      body: "",
      enabled: true,
    });

    const highlightedBody = computed(() => {
      const src = form.body + "\n";
      if (hljsReady.value) {
        const hljs = window.hljs;
        if (hljs && typeof hljs.getLanguage === "function" && hljs.getLanguage("markdown")) {
          try {
            return hljs.highlight(src, { language: "markdown" }).value;
          } catch (_e) {}
        }
      }
      return escapeHtml(src);
    });

    watch(
      () => form.body,
      (body) => {
        if (body && !hljsReady.value) {
          ensureHighlight(() => {
            hljsReady.value = true;
          });
        }
      }
    );

    function onScroll(e) {
      const pre = highlightEl.value;
      if (pre) {
        pre.scrollTop = e.target.scrollTop;
        pre.scrollLeft = e.target.scrollLeft;
      }
    }

    function setStatus(msg, isErr = false) {
      status.value = msg;
      statusError.value = !!isErr;
    }

    function resetForm() {
      editing.value = "";
      form.name = "";
      form.description = "";
      form.body = "";
      form.enabled = true;
      setStatus("");
    }

    async function load() {
      authed.value = isAuthenticated();
      if (!authed.value) {
        skills.value = [];
        loaded.value = true;
        return;
      }
      try {
        const body = await api.get("/api/skills");
        skills.value = body.data || [];
      } catch (e) {
        console.warn("skills list failed:", e);
        skills.value = [];
      }
      loaded.value = true;
    }

    function edit(s) {
      editing.value = s.name;
      form.name = s.name;
      form.description = s.description || "";
      form.body = s.body || "";
      form.enabled = !!s.enabled;
      setStatus("");
    }

    async function onSubmit() {
      const name = form.name.trim();
      if (!name) {
        setStatus("Name is required.", true);
        return;
      }
      if (!form.body.trim()) {
        setStatus("Body must not be empty.", true);
        return;
      }
      busy.value = true;
      setStatus(editing.value ? "Saving…" : "Adding…");
      try {
        const payload = {
          name,
          description: form.description,
          body: form.body,
          enabled: form.enabled,
        };
        if (editing.value) {
          await api.put(`/api/skills/${encodeURIComponent(editing.value)}`, payload);
          setStatus(`Saved "${name}".`);
        } else {
          await api.post("/api/skills", payload);
          setStatus(`Added "${name}".`);
        }
        resetForm();
        await load();
      } catch (e) {
        setStatus(`Save failed: ${e.data?.error || e.message}`, true);
      } finally {
        busy.value = false;
      }
    }

    async function toggle(s) {
      try {
        await api.put(`/api/skills/${encodeURIComponent(s.name)}`, {
          name: s.name,
          description: s.description,
          body: s.body,
          enabled: !s.enabled,
          position: s.position,
        });
      } catch (e) {
        window.alert(`Toggle failed: ${e.data?.error || e.message}`);
        return;
      }
      await load();
    }

    async function remove(name) {
      if (!(await window.nagentConfirm(`Delete the skill "${name}"?`, { confirmLabel: "Delete" }))) return;
      try {
        await api.del(`/api/skills/${encodeURIComponent(name)}`);
      } catch (e) {
        if (e.status !== 404) {
          window.alert(`Delete failed: ${e.data?.error || e.message}`);
          return;
        }
      }
      if (editing.value === name) resetForm();
      await load();
    }

    load();
    return {
      authed, skills, loaded, editing, busy, status, statusError, form,
      highlightedBody, highlightEl, onScroll,
      onSubmit, edit, toggle, remove, resetForm,
    };
  },
};

function mountSkillsSettings() {
  mountApp("#settings-skills", SkillsSettings);
}

window.addEventListener("app-shell-mounted", mountSkillsSettings);
mountSkillsSettings();
