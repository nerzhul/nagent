import { computed, ref, watch, onMounted, nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, useLocalStorage } from "/static/vue-support.js";
import { store, refreshAuthFromGlobal } from "/static/store.js";
import { getActiveId, loadSessions, sortedSessions, getSessionListSnapshot, sessionListSink } from "/static/chat-sessions.js";
import { setThemeMode } from "/static/theme.js";
import { mode } from "/static/mode.js";

const currentMode = ref(mode.current());
document.addEventListener("modechange", (e) => {
  currentMode.value = (e.detail && e.detail.mode) || mode.current();
});

let currentLoadBadges = null;
const refreshBadges = () => currentLoadBadges?.();
window.addEventListener("hashchange", refreshBadges);
document.addEventListener("nagent:badges-refresh", refreshBadges);

const AppSidebar = {
  setup() {
    const collapsed = computed({
      get: () => store.sidebar.collapsed,
      set: (v) => {
        store.sidebar.collapsed = !!v;
      },
    });
    const loggingOut = computed({
      get: () => store.sidebar.loggingOut,
      set: (v) => {
        store.sidebar.loggingOut = !!v;
      },
    });

    const authUser = computed(() => store.auth.user);
    const authVisible = computed(() => store.auth.probed);
    const authText = computed(() =>
      authUser.value ? authUser.value.email : "Not signed in",
    );
    const authTitle = computed(() =>
      authUser.value
        ? `Logged in as ${authUser.value.email}`
        : "Sign in to access the chat view",
    );
    const backendVersion = computed(() => store.versions.backend);
    const frontendVersion = computed(() => store.versions.frontend);

    const themeMode = computed({
      get: () => store.ui.theme,
      set: (v) => {
        store.ui.theme = v;
      },
    });
    const themeToggleTitle = computed(() => `Theme: ${themeMode.value} — click to switch (auto / light / dark)`);

    function cycleTheme() {
      const next = themeMode.value === "auto" ? "light" : themeMode.value === "light" ? "dark" : "auto";
      setThemeMode(next);
      themeMode.value = next;
    }

    const api = useApi();
    const badges = computed(() => store.ui.badges);

    const chatsOpenRaw = useLocalStorage("nagent.sidebar.chatsOpen", "1");
    const chatsOpen = computed({
      get: () => chatsOpenRaw.value !== "0",
      set: (v) => {
        chatsOpenRaw.value = v ? "1" : "0";
      },
    });

    function toggleChats() {
      chatsOpen.value = !chatsOpen.value;
    }

    // Tasks sub-navigation (Blueprints): collapsed by default, the
    // caret on the Tasks button toggles it, choice persisted.
    const tasksSubOpenRaw = useLocalStorage("nagent.sidebar.tasksSubOpen", "0");
    const tasksSubOpen = computed({
      get: () => tasksSubOpenRaw.value === "1",
      set: (v) => {
        tasksSubOpenRaw.value = v ? "1" : "0";
      },
    });

    function toggleTasksSub() {
      tasksSubOpen.value = !tasksSubOpen.value;
    }

    const snap = getSessionListSnapshot();
    const sessions = ref(
      snap && Array.isArray(snap.sessions) ? snap.sessions : sortedSessions(loadSessions()),
    );
    const activeSessionId = ref((snap && snap.active) || getActiveId() || "");

    function setSessions(list, active) {
      sessions.value = Array.isArray(list) ? list : [];
      activeSessionId.value = active || "";
      refreshServerFilter();
    }
    sessionListSink.current = { setSessions };

    const SESSION_LIST_CAP = 100;
    const sessionSearch = ref("");
    const serverFiltered = ref(null);
    const messageMatches = ref([]);
    let searchDebounce = null;

    const filteredSessions = computed(() => {
      const q = sessionSearch.value.trim().toLowerCase();
      const base = serverFiltered.value || sessions.value;
      if (!q) return base;
      return base.filter((s) => (s.title || "").toLowerCase().includes(q));
    });
    const activeSessions = computed(() => filteredSessions.value.filter((s) => !s.archived));
    const archivedSessions = computed(() => filteredSessions.value.filter((s) => s.archived));

    const archivedOpenRaw = useLocalStorage("nagent.sidebar.archivedOpen", "0");
    const archivedOpen = computed({
      get: () => archivedOpenRaw.value !== "0",
      set: (v) => {
        archivedOpenRaw.value = v ? "1" : "0";
      },
    });

    function toggleArchived() {
      archivedOpen.value = !archivedOpen.value;
    }

    function mapSessionRow(r) {
      return {
        id: r.id,
        title: r.title || "New chat",
        createdAt: Date.parse(r.created_at) || Date.now(),
        updatedAt: Date.parse(r.last_seen_at) || Date.now(),
        archived: r.archived === true,
      };
    }

    async function searchSessionsOnServer(q) {
      try {
        const resp = await fetch(
          `/v1/chat/sessions?q=${encodeURIComponent(q)}&include_archived=true`,
        );
        if (!resp.ok) return null;
        const body = await resp.json();
        const rows = Array.isArray(body?.data) ? body.data : [];
        return rows
          .filter((r) => r && typeof r.id === "string")
          .map(mapSessionRow);
      } catch (_e) {
        return null;
      }
    }

    async function searchMessagesOnServer(q) {
      try {
        const resp = await fetch(`/v1/chat/search/messages?q=${encodeURIComponent(q)}`);
        if (!resp.ok) return [];
        const body = await resp.json();
        return Array.isArray(body?.data) ? body.data : [];
      } catch (_e) {
        return [];
      }
    }

    function refreshServerFilter() {
      if (searchDebounce) clearTimeout(searchDebounce);
      searchDebounce = setTimeout(() => {
        const q = sessionSearch.value.trim();
        if (!q) {
          serverFiltered.value = null;
          messageMatches.value = [];
          return;
        }
        void searchMessagesOnServer(q).then((rows) => {
          if (sessionSearch.value.trim() === q) messageMatches.value = rows;
        });
        if (sessions.value.length < SESSION_LIST_CAP) {
          serverFiltered.value = null;
          return;
        }
        void searchSessionsOnServer(q).then((rows) => {
          if (sessionSearch.value.trim() === q) serverFiltered.value = rows;
        });
      }, 150);
    }
    watch(sessionSearch, refreshServerFilter);

    const MARQUEE_SPEED_PX_S = 34;
    const MARQUEE_GAP_PX = 40;

    function applyMarquee(btn) {
      const text = btn.querySelector(".chat-session-title-text");
      if (!text) return;
      btn.classList.remove("chat-session-title--marquee");
      text.removeAttribute("data-marquee-tail");
      btn.style.removeProperty("--marquee-shift");
      btn.style.removeProperty("--marquee-duration");
      btn.style.setProperty("--marquee-gap", `${MARQUEE_GAP_PX}px`);
      const cs = getComputedStyle(btn);
      const padX = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight);
      const textWidth = text.scrollWidth;
      if (textWidth - (btn.clientWidth - padX) <= 1) {
        btn.style.removeProperty("--marquee-gap");
        return;
      }
      btn.classList.add("chat-session-title--marquee");
      text.setAttribute("data-marquee-tail", text.textContent);
      const shift = textWidth + MARQUEE_GAP_PX;
      btn.style.setProperty("--marquee-shift", `-${shift}px`);
      btn.style.setProperty("--marquee-duration", `${(shift / MARQUEE_SPEED_PX_S).toFixed(2)}s`);
    }

    function syncMarquees() {
      for (const btn of document.querySelectorAll(
        "#chat-sessions .chat-session-title, #chat-sessions-archived .chat-session-title",
      )) {
        applyMarquee(btn);
      }
    }

    let marqueeObserver = null;

    watch(sessions, () => nextTick(syncMarquees), { deep: false });
    watch([activeSessions, archivedSessions], () => nextTick(syncMarquees), { deep: false });
    watch(collapsed, () => nextTick(syncMarquees));
    watch(chatsOpen, () => nextTick(syncMarquees));
    watch(archivedOpen, () => nextTick(syncMarquees));

    function onSwitch(s) {
      document.dispatchEvent(new CustomEvent("nagent:session-switch", { detail: { id: s.id } }));
    }

    function onMessageMatchClick(m) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-switch", { detail: { id: m.session_id } }),
      );
      let attempts = 0;
      const tryScroll = () => {
        const el = document.querySelector(`[data-message-id="${CSS.escape(m.id)}"]`);
        if (el) {
          el.scrollIntoView({ block: "center", behavior: "smooth" });
          el.classList.add("chat-message--highlight");
          setTimeout(() => el.classList.remove("chat-message--highlight"), 2000);
        } else if (attempts < 20) {
          attempts++;
          setTimeout(tryScroll, 100);
        }
      };
      setTimeout(tryScroll, 200);
      sessionSearch.value = "";
    }

    function onDelete(s) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-delete", { detail: { id: s.id, title: s.title || "" } }),
      );
    }

    function onArchive(s, archived) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-archive", {
          detail: { id: s.id, title: s.title || "", archived: !!archived },
        }),
      );
    }

    function onSummarize(s) {
      document.dispatchEvent(
        new CustomEvent("nagent:session-summarize", {
          detail: { id: s.id, title: s.title || "" },
        }),
      );
    }

    function badgeLabel(kind) {
      const n = store.ui.badges[kind] || 0;
      return n > 99 ? "99+" : String(n);
    }

    async function loadBadges() {
      const prsBtn = document.getElementById("mode-prs-btn");
      const storiesBtn = document.getElementById("mode-stories-btn");
      if (prsBtn && !prsBtn.hidden) {
        try {
          const body = await api.get("/api/integrations/github/prs?state=open&limit=100");
          const d = (body && body.data) || {};
          const list = Array.isArray(d) ? d : (Array.isArray(d.prs) ? d.prs : []);
          store.ui.badges.prs = list.length;
        } catch {
          store.ui.badges.prs = 0;
        }
      } else {
        store.ui.badges.prs = 0;
      }
      if (storiesBtn && !storiesBtn.hidden) {
        try {
          const body = await api.get("/api/integrations/shortcut/stories?limit=100");
          const d = (body && body.data) || {};
          store.ui.badges.stories = typeof d.count === "number" ? d.count : (Array.isArray(d) ? d.length : 0);
        } catch {
          store.ui.badges.stories = 0;
        }
      } else {
        store.ui.badges.stories = 0;
      }
    }

    function applyClass(v) {
      const aside = document.getElementById("app-sidebar");
      if (aside) aside.classList.toggle("sidebar-collapsed", v);
    }

    function toggle() {
      collapsed.value = !collapsed.value;
    }

    watch(collapsed, (v) => applyClass(v));

    function onSignIn() {
      window.nagentAuth?.showLoginModal(false);
    }

    async function onSignOut() {
      const user = authUser.value;
      if (!user) return;
      loggingOut.value = true;
      try {
        await fetch("/api/auth/logout", {
          method: "POST",
          headers: { "x-csrf-token": user.csrf_token },
          credentials: "same-origin",
        });
      } catch (e) {
        console.warn("logout request failed:", e);
      }
      loggingOut.value = false;
      window.dispatchEvent(new CustomEvent("nagent:logout"));
    }

    onMounted(() => {
      applyClass(collapsed.value);
      refreshAuthFromGlobal();
      mode.rebind();
      document.dispatchEvent(new CustomEvent("nagent:sidebar-vue-mounted"));
      loadBadges();
      syncMarquees();
      const list = document.getElementById("chat-sessions");
      if (list && typeof ResizeObserver === "function") {
        marqueeObserver = new ResizeObserver(() => syncMarquees());
        marqueeObserver.observe(list);
      }
    });

    currentLoadBadges = loadBadges;

    return {
      collapsed,
      toggle,
      chatsOpen,
      toggleChats,
      tasksSubOpen,
      toggleTasksSub,
      currentMode,
      sessions,
      sessionSearch,
      messageMatches,
      activeSessions,
      archivedSessions,
      archivedOpen,
      toggleArchived,
      activeSessionId,
      onSwitch,
      onMessageMatchClick,
      onDelete,
      onArchive,
      onSummarize,
      authVisible,
      authText,
      authTitle,
      authUser,
      loggingOut,
      backendVersion,
      frontendVersion,
      themeMode,
      themeToggleTitle,
      cycleTheme,
      badges,
      badgeLabel,
      onSignIn,
      onSignOut,
    };
  },
};

function mountSidebar() {
  mountApp("#app-sidebar", AppSidebar);
}

window.addEventListener("app-shell-mounted", mountSidebar);
mountSidebar();
