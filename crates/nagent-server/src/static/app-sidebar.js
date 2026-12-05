import { computed, watch, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { store, refreshAuthFromGlobal, setVersions } from "/static/store.js";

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
      window.__nagentTheme?.set?.(next);
      themeMode.value = next;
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
      window.__nagentMode?.rebind?.();
    });

    window.__nagentSidebar = { refreshAuth: refreshAuthFromGlobal, setVersions };

    return {
      collapsed,
      toggle,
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
