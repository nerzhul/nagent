import { ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

// Stable export settings-io.js drives the dialog through; the implementation
// is recreated by setup() on every mount.
let impl = null;

export const exportDialog = {
  open: () => impl?.open(),
  close: () => impl?.close(),
  showError: (msg) => impl?.showError(msg),
  done: () => impl?.done(),
};

const SettingsExportDialog = {
  setup() {
    const password = ref("");
    const error = ref("");
    const busy = ref(false);

    function dlg() {
      return document.getElementById("settings-export-dialog");
    }

    function open() {
      password.value = "";
      error.value = "";
      busy.value = false;
      const d = dlg();
      if (d && !d.open) d.showModal();
      d?.querySelector("#settings-export-password")?.focus();
    }

    function close() {
      const d = dlg();
      if (d && d.open) d.close();
    }

    function onSubmit() {
      if (busy.value || !password.value) return;
      busy.value = true;
      error.value = "";
      document.dispatchEvent(
        new CustomEvent("nagent:settings-export-submit", {
          detail: { password: password.value },
        }),
      );
    }

    function onCancel() {
      close();
      document.dispatchEvent(new CustomEvent("nagent:settings-export-cancelled"));
    }

    impl = {
      open,
      close,
      showError(msg) {
        error.value = msg;
        busy.value = false;
      },
      done() {
        busy.value = false;
        close();
      },
    };

    return { password, error, busy, onSubmit, onCancel };
  },
};

mountApp("#settings-export-host", SettingsExportDialog);
