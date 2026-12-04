import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import { currentFlags, loadFromServer, saveToServer } from "/static/preferences.js";

function toView(f) {
  return {
    location: !!f.location,
    timezone: !!f.timezone,
    reply_language: f.reply_language || "",
    memory_enabled: !!f.memory_enabled,
  };
}

const PrivacySettings = {
  setup() {
    const prefs = ref(toView(currentFlags()));
    function persist(mutate) {
      const f = currentFlags();
      mutate(f);
      saveToServer(
        f.location,
        f.timezone,
        f.reply_language,
        f.additional_instructions,
        f.temperature,
        f.memory_enabled,
      );
      prefs.value = toView(f);
    }
    loadFromServer().then((p) => {
      prefs.value = toView(p);
    });
    return {
      prefs,
      onLocation: (e) => persist((f) => { f.location = e.target.checked; }),
      onTimezone: (e) => persist((f) => { f.timezone = e.target.checked; }),
      onMemory: (e) => persist((f) => { f.memory_enabled = e.target.checked; }),
      onReplyLanguage: (e) => persist((f) => { f.reply_language = e.target.value || null; }),
    };
  },
};

function mountPrivacySettings() {
  mountApp("#settings-privacy", PrivacySettings);
}

window.addEventListener("app-shell-mounted", mountPrivacySettings);
mountPrivacySettings();
