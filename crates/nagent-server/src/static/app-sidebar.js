import { ref, watch, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

const SIDEBAR_STORAGE_KEY = "nagent.sidebar.collapsed";

const AppSidebar = {
  setup() {
    const collapsed = ref(
      window.__nagentMode?.sidebarCollapsed?.() ?? false,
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

    onMounted(() => {
      applyClass(collapsed.value);
      window.__nagentMode?.rebind?.();
    });

    return { collapsed, toggle };
  },
};

function mountSidebar() {
  mountApp("#app-sidebar", AppSidebar);
}

window.addEventListener("app-shell-mounted", mountSidebar);
mountSidebar();
