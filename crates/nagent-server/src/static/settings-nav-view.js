import { reactive, computed, ref, onMounted } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { t, onLangChange } from "/static/i18n.js";

function purifySvg(inner) {
  if (window.DOMPurify?.sanitize) {
    return window.DOMPurify.sanitize(inner, { USE_PROFILES: { svg: true } });
  }
  return inner;
}

const SECTIONS = [
  {
    id: "privacy",
    label: "Privacy",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M12 3l8 3.5v5c0 4.4-3.4 8.4-8 9.5-4.6-1.1-8-5.1-8-9.5v-5L12 3z"/><rect x="9" y="11" width="6" height="5" rx="1" fill="currentColor"/>'),
  },
  {
    id: "memory",
    label: "Memory",
    icon: purifySvg('<ellipse cx="12" cy="6" rx="7" ry="3" fill="none" stroke="currentColor" stroke-width="1.6"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M5 6v6c0 1.66 3.13 3 7 3s7-1.34 7-3V6"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M5 12v6c0 1.66 3.13 3 7 3s7-1.34 7-3v-6"/>'),
  },
  {
    id: "llm",
    label: "LLM",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M4 7h10M4 17h10M18 7l2 0M18 17l2 0"/><circle cx="17" cy="7" r="1.6" fill="currentColor"/><circle cx="17" cy="17" r="1.6" fill="currentColor"/>'),
  },
  {
    id: "integrations",
    label: "Integrations",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M9.5 14.5a3.5 3.5 0 0 0 5 0l3-3a3.5 3.5 0 0 0-5-5l-1 1"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M14.5 9.5a3.5 3.5 0 0 0-5 0l-3 3a3.5 3.5 0 0 0 5 5l1-1"/>'),
  },
  {
    id: "mcp",
    label: "MCP",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M8 4v4M16 4v4M5 8h14v12H5z"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M9 13h6M9 16.5h4"/>'),
  },
  {
    id: "skills",
    label: "Skills",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9L12 3z"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M18.5 15.5l.9 2.1 2.1.9-2.1.9-.9 2.1-.9-2.1-2.1-.9 2.1-.9.9-2.1z"/>'),
  },
  {
    id: "tools",
    label: "Tools",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M14.7 6.3a4.2 4.2 0 0 0-5.6 5.6L4 17v3h3l5.1-5.1a4.2 4.2 0 0 0 5.6-5.6l-2.7 2.7-2.2-.6-.6-2.2 2.5-2.7z"/>'),
  },
  {
    id: "audit",
    label: "Audit",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M9 5H7a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2"/><rect x="9" y="3" width="6" height="4" rx="1" fill="none" stroke="currentColor" stroke-width="1.6"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M9 12h6M9 16h4"/>'),
  },
  {
    id: "notifications",
    label: "Notifications",
    icon: purifySvg('<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" d="M18 16v-5c0-3.07-1.64-5.64-4.5-6.32V4c0-.83-.67-1.5-1.5-1.5s-1.5.67-1.5 1.5v.68C7.63 5.36 6 7.92 6 11v5l-2 2v1h16v-1l-2-2z"/><path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" d="M10 20a2 2 0 0 0 4 0"/>'),
  },
];

function readStoredSection() {
  try {
    return localStorage.getItem("nagent.settings.section") || "privacy";
  } catch (_e) {
    return "privacy";
  }
}

const navState = reactive({
  activeSection: readStoredSection(),
  skillsEnabled: true,
  remindersEnabled: true,
});

document.addEventListener("settingssectionchange", (e) => {
  const section = e.detail && e.detail.section;
  if (section) navState.activeSection = section;
});

export const settingsNav = {
  setActive(section) {
    navState.activeSection = section;
  },
};

const SettingsNav = {
  setup() {
    const skillsEnabled = ref(navState.skillsEnabled);
    const remindersEnabled = ref(navState.remindersEnabled);
    const langVersion = ref(0);
    onLangChange(() => { langVersion.value += 1; });
    onMounted(async () => {
      document.dispatchEvent(new CustomEvent("nagent:settings-nav-mounted"));
      try {
        const resp = await fetch("/api/features", {
          credentials: "same-origin",
          cache: "no-store",
          headers: { Accept: "application/json" },
        });
        if (resp.ok) {
          const body = await resp.json();
          skillsEnabled.value = Boolean(body.skills);
          remindersEnabled.value = Boolean(body.reminders);
          if (!skillsEnabled.value && navState.activeSection === "skills") {
            document.dispatchEvent(new CustomEvent("nagent:settings-section-request", {
              detail: { section: "privacy" },
            }));
            navState.activeSection = "privacy";
          }
          if (!remindersEnabled.value && navState.activeSection === "notifications") {
            document.dispatchEvent(new CustomEvent("nagent:settings-section-request", {
              detail: { section: "privacy" },
            }));
            navState.activeSection = "privacy";
          }
        }
      } catch (e) {
        skillsEnabled.value = true;
        remindersEnabled.value = true;
      }
    });
    return {
      sections: computed(() => {
        void langVersion.value;
        let list = SECTIONS;
        if (!skillsEnabled.value) list = list.filter((s) => s.id !== "skills");
        if (!remindersEnabled.value) list = list.filter((s) => s.id !== "notifications");
        return list.map((s) => ({ ...s, label: t(`settings.section.${s.id}`) }));
      }),
      activeSection: computed(() => navState.activeSection),
    };
  },
};

function mountSettingsNav() {
  mountApp("#settings-nav", SettingsNav);
}

window.addEventListener("app-shell-mounted", mountSettingsNav);
mountSettingsNav();
