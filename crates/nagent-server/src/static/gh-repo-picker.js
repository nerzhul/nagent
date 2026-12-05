import { createApp, ref, computed, reactive } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { useApi } from "/static/vue-support.js";

let pickerApi = null;

const RepoPicker = {
  template: `
    <div v-if="open" class="gh-picker-overlay" @click.self="close">
      <div class="gh-picker-modal" role="dialog" aria-modal="true" aria-labelledby="gh-picker-title">
        <button type="button" class="gh-picker-close" aria-label="Close" @click="close">×</button>
        <header class="gh-picker-header" id="gh-picker-title">
          <h3>Dashboard repositories</h3>
          <p class="gh-picker-sub">Tick the repositories shown in the PRs tab. Owners and repos are merged across every configured GitHub account.</p>
        </header>
        <p class="gh-picker-status" role="status" aria-live="polite" :data-state="statusState">{{ status }}</p>
        <div class="gh-picker-body">
          <div class="gh-picker-owners">
            <h4>Organizations &amp; you</h4>
            <div class="gh-picker-owners-list">
              <div v-if="ownersLoading" class="nagent-loader" role="status">Loading owners…</div>
              <div v-else-if="ownersError" class="gh-picker-empty">Could not load owners.</div>
              <button v-for="o in ownerEntries" :key="o.login" type="button"
                      class="gh-picker-owner" :class="{ active: o.login === selectedOwner }"
                      @click="pickOwner(o.login)">{{ o.self ? "Your repositories (@" + o.login + ")" : o.login }}<span v-if="!o.self" class="gh-picker-owner-account">{{ o.account }}</span></button>
            </div>
          </div>
          <div class="gh-picker-repos-pane">
            <div class="gh-picker-repos-toolbar">
              <input type="search" class="gh-picker-search" placeholder="Filter repositories…"
                     autocomplete="off" :spellcheck="false" v-model="query">
              <label class="gh-picker-archived-toggle">
                <input type="checkbox" v-model="showArchived" @change="reloadOwnerRepos">
                Show archived
              </label>
            </div>
            <ul class="gh-picker-repos" :aria-busy="reposBusy ? 'true' : null">
              <li v-if="reposBusy" class="gh-picker-loader">
                <div class="nagent-loader" role="status">Loading {{ selectedOwner }}'s repositories…</div>
              </li>
              <template v-else>
                <li v-for="repo in filteredRepos" :key="repo.full_name" class="gh-picker-repo">
                  <label>
                    <input type="checkbox" :checked="selected.has(repo.full_name)"
                           @change="toggleRepo(repo.full_name, $event)">
                    <span class="gh-picker-repo-name" :title="repo.description || ''">{{ repo.full_name }}</span>
                    <span v-if="repo.private" class="gh-picker-badge">private</span>
                    <span v-if="repo.archived" class="gh-picker-badge">archived</span>
                  </label>
                </li>
                <li v-if="!filteredRepos.length" class="gh-picker-empty">No repositories here.</li>
              </template>
            </ul>
          </div>
        </div>
        <div class="gh-picker-footer">
          <span class="gh-picker-count">{{ selected.size }} selected</span>
          <button type="button" class="ghost" @click="close">Cancel</button>
          <button type="button" class="primary" :disabled="saving" @click="save">Save</button>
        </div>
      </div>
    </div>`,
  setup() {
    const api = useApi();
    const INTEGRATION_PATH = "/api/integrations/github";
    const OWNERS_PATH = "/api/integrations/github/owners";
    const open = ref(false);
    const owners = ref(null);
    const ownersLoading = ref(false);
    const ownersError = ref(false);
    const selectedOwner = ref("");
    const ownerAccounts = reactive({});
    const ownerRepos = ref([]);
    const reposBusy = ref(false);
    const query = ref("");
    const showArchived = ref(false);
    const selected = ref(new Set());
    const saving = ref(false);
    const status = ref("");
    const statusState = ref("");

    function setStatus(msg, state) {
      status.value = msg || "";
      statusState.value = state || "";
    }

    async function loadSavedRepos() {
      const svc = await api.get(INTEGRATION_PATH);
      const field = (svc.fields || []).find((f) => f.key === "dashboard_repos");
      if (!field || typeof field.value !== "string" || !field.value) return [];
      try {
        const parsed = JSON.parse(field.value);
        return Array.isArray(parsed) ? parsed.filter((r) => typeof r === "string") : [];
      } catch (_e) {
        return [];
      }
    }

    const ownerEntries = computed(() => {
      const list = (owners.value && owners.value.owners) || [];
      return list
        .map((o) => ({ login: o.login, account: o.account || "default", self: o.via === "self" }))
        .filter((o) => !!o.login);
    });

    const filteredRepos = computed(() => {
      const q = query.value.trim().toLowerCase();
      if (!q) return ownerRepos.value;
      return ownerRepos.value.filter((r) => (r.full_name || "").toLowerCase().includes(q));
    });

    async function loadOwnerRepos(owner) {
      setStatus(`Loading ${owner}'s repositories…`, "pending");
      reposBusy.value = true;
      try {
        const qs = new URLSearchParams({ account: ownerAccounts[owner] || "default" });
        if (showArchived.value) qs.set("include_archived", "true");
        const body = await api.get(
          `${OWNERS_PATH}/${encodeURIComponent(owner)}/repos?${qs.toString()}`,
        );
        ownerRepos.value = (body.data && body.data.repos) || [];
        setStatus("", "");
      } catch (e) {
        ownerRepos.value = [];
        setStatus(
          e.status === 404
            ? `No configured account covers ${owner} — add the org to an account first.`
            : `Failed to load ${owner}'s repositories: ${e.message}`,
          "error",
        );
      } finally {
        reposBusy.value = false;
      }
    }

    function reloadOwnerRepos() {
      if (selectedOwner.value) loadOwnerRepos(selectedOwner.value);
    }

    function pickOwner(login) {
      selectedOwner.value = login;
      loadOwnerRepos(login);
    }

    function toggleRepo(name, ev) {
      const next = new Set(selected.value);
      if (ev.target.checked) next.add(name);
      else next.delete(name);
      selected.value = next;
    }

    async function save() {
      if (saving.value) return;
      saving.value = true;
      setStatus("Saving…", "pending");
      try {
        const payload = JSON.stringify([...selected.value]);
        await api.put(`${INTEGRATION_PATH}/credentials`, { fields: { dashboard_repos: payload } });
        for (const input of document.querySelectorAll('[data-key="dashboard_repos"]')) {
          input.value = payload;
        }
        document.dispatchEvent(
          new CustomEvent("integrationsupdated", { detail: { service: "github" } }),
        );
        close();
      } catch (e) {
        setStatus(`Save failed: ${e.message}`, "error");
      } finally {
        saving.value = false;
      }
    }

    async function openPicker() {
      open.value = true;
      owners.value = null;
      ownersLoading.value = true;
      ownersError.value = false;
      selectedOwner.value = "";
      ownerRepos.value = [];
      query.value = "";
      showArchived.value = false;
      selected.value = new Set();
      saving.value = false;
      setStatus("Loading…", "pending");
      try {
        const saved = await loadSavedRepos();
        for (const r of saved) selected.value.add(r);
        const body = await api.get(OWNERS_PATH);
        owners.value = body.data;
        for (const k of Object.keys(ownerAccounts)) delete ownerAccounts[k];
        for (const o of owners.value.owners || []) {
          if (o.login) ownerAccounts[o.login] = o.account || "default";
        }
        const ownerList = owners.value.owners || [];
        selectedOwner.value = owners.value.user || (ownerList[0] && ownerList[0].login) || "";
        ownersLoading.value = false;
        setStatus("", "");
        if (selectedOwner.value) await loadOwnerRepos(selectedOwner.value);
      } catch (e) {
        ownersLoading.value = false;
        ownersError.value = true;
        setStatus(
          e.status === 400
            ? "The GitHub integration is not configured — save a personal access token first."
            : `Failed to load: ${e.message}`,
          "error",
        );
      }
    }

    function close() {
      open.value = false;
    }

    function onKey(e) {
      if (e.key === "Escape" && open.value) close();
    }
    document.addEventListener("keydown", onKey);

    pickerApi = { open: openPicker };

    return {
      open, ownersLoading, ownersError, ownerEntries, selectedOwner, query,
      showArchived, reposBusy, filteredRepos, selected, saving, status, statusState,
      pickOwner, reloadOwnerRepos, toggleRepo, save, close,
    };
  },
};

function mountPickerHost() {
  const el = document.getElementById("vue-picker-host");
  if (!el || el.__vue_app__) return;
  const app = createApp(RepoPicker);
  app.mount(el);
}

mountPickerHost();
window.addEventListener("app-shell-mounted", mountPickerHost);

window.__nagentGithubRepoPicker = { open: () => pickerApi?.open() };
