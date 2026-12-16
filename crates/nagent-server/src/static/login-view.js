import { ref, watch, nextTick } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp } from "/static/vue-support.js";

// The modal API is created when Vue mounts the component; auth.js reads it
// through getLoginApi() and injects its submit handler through
// setLoginSubmitHandler() (auth.js evaluates after this module, so the
// injection direction keeps the import graph acyclic).
let loginApi = null;
let submitHandler = null;

export function getLoginApi() {
  return loginApi;
}

export function setLoginSubmitHandler(fn) {
  submitHandler = fn;
}

const LoginModal = {
  setup() {
    const email = ref("");
    const password = ref("");
    const error = ref("");
    const submitting = ref(false);
    const force = ref(false);

    function dlg() {
      return document.getElementById("login-modal");
    }

    watch(force, (v) => {
      const d = dlg();
      if (d) d.classList.toggle("login-modal--forced", v);
    });

    function open(f) {
      force.value = !!f;
      error.value = "";
      password.value = "";
      submitting.value = false;
      const d = dlg();
      if (d && !d.open) d.showModal();
      nextTick(() => document.getElementById("login-email")?.focus());
    }

    function close() {
      force.value = false;
      const d = dlg();
      if (d && d.open) d.close();
    }

    function onSubmit() {
      if (submitting.value || !email.value || !password.value) return;
      submitting.value = true;
      error.value = "";
      Promise.resolve(
        submitHandler?.(email.value, password.value),
      ).catch((err) => {
        error.value = `network error: ${err}`;
      }).finally(() => {
        submitting.value = false;
      });
    }

    function onCancel() {
      close();
    }

    loginApi = {
      open,
      close,
      setEmail(v) {
        email.value = v ?? "";
      },
      showError(msg) {
        error.value = msg;
      },
      setForce(f) {
        force.value = !!f;
      },
    };

    return { email, password, error, submitting, force, onSubmit, onCancel };
  },
};

mountApp("#login-modal", LoginModal);
