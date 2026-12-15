import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";
import {
  notificationsEnabled,
  setNotificationsEnabled,
  notificationPermission,
  requestNotificationPermission,
} from "/static/chat/activity.js";

const NotificationsSettings = {
  setup() {
    const enabled = ref(notificationsEnabled());
    const permission = ref(notificationPermission());

    async function toggle(event) {
      const wantOn = event.target.checked;
      if (wantOn) {
        const result = await requestNotificationPermission();
        permission.value = result;
        if (result !== "granted") {
          event.target.checked = false;
          enabled.value = false;
          return;
        }
      }
      setNotificationsEnabled(wantOn);
      enabled.value = wantOn;
    }

    return { enabled, permission, toggle };
  },
};

function mountNotificationsSettings() {
  mountApp("#settings-notifications", NotificationsSettings);
}

window.addEventListener("app-shell-mounted", mountNotificationsSettings);
mountNotificationsSettings();