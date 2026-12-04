import { ref, computed, watch, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const SIDEBAR_STORAGE_KEY = "nagent.sidebar.collapsed";

const AppSidebar = {
  setup() {
    const collapsed = ref(
      window.__nagentMode?.sidebarCollapsed?.() ?? false,
    );
    const authUser = ref(null);
    const authProbed = ref(false);
    const loggingOut = ref(false);
    const backendVersion = ref("…");
    const frontendVersion = ref("…");

    const authVisible = computed(() => authProbed.value);
    const authText = computed(() =>
      authUser.value ? authUser.value.email : "Not signed in",
    );
    const authTitle = computed(() =>
      authUser.value
        ? `Logged in as ${authUser.value.email}`
        : "Sign in to access the chat view",
    );

    function applyClass(v) {
      const aside = document.getElementById("app-sidebar");
      if (aside) aside.classList.toggle("sidebar-collapsed", v);
    }

    function toggle() {
      collapsed.value = !collapsed.value;
      try {
        localStorage.setItem(SIDEBAR_STORAGE_KEY, collapsed.value ? "1" : "0");
      } catch (_e) { /* private mode: keep the in-page toggle */ }
    }

    watch(collapsed, (v) => applyClass(v));

    function refreshAuth() {
      const auth = window.nagentAuth;
      if (!auth) return;
      authUser.value = auth.getUser();
      authProbed.value = auth.isProbed();
    }

    function setVersions(v) {
      if (!v) return;
      if (typeof v.backend === "string" && v.backend) backendVersion.value = v.backend;
      if (typeof v.frontend === "string" && v.frontend) frontendVersion.value = v.frontend;
    }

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
      refreshAuth();
      window.__nagentMode?.rebind?.();
    });

    window.__nagentSidebar = { refreshAuth, setVersions };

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
