import { getLoginApi, setLoginSubmitHandler } from "/static/login-view.js";

const state = {
  user: null,

  probed: false,
};

const loginModal = document.getElementById("login-modal");
const loginForm = document.getElementById("login-form");
const loginEmailInput = document.getElementById("login-email");
const loginPasswordInput = document.getElementById("login-password");
const loginError = document.getElementById("login-error");
const loginSubmit = document.getElementById("login-submit");
const loginCancel = document.getElementById("login-cancel");
const appRoot = document.getElementById("app-root");
const appShellTemplate = document.getElementById("app-shell-template");

async function probe() {
  let r;
  try {
    r = await fetch("/api/me", {
      cache: "no-store",
      credentials: "same-origin",
    });
  } catch (e) {
    console.warn("auth probe failed:", e);
    return;
  }
  if (r.status === 200) {
    state.user = await r.json();
    state.probed = true;
    mountShell();
  } else if (r.status === 404) {
    state.user = null;
    state.probed = false;
    mountShell();
  } else if (r.status === 401) {
    state.user = null;
    state.probed = true;
    showLoginModal(true);
  } else {
    console.warn("unexpected /api/me status:", r.status);
  }
}

function mountShell() {
  if (!appRoot || !appShellTemplate) return;
  if (appRoot.firstChild) return; 
  appRoot.appendChild(appShellTemplate.content.cloneNode(true));

  window.dispatchEvent(new CustomEvent("app-shell-mounted"));
}

function unmountShell() {
  if (!appRoot) return;

  appRoot.replaceChildren();
  state.user = null;
  state.probed = true;
}

function showLoginModal(force) {
  if (!loginModal) return;

  const hook = getLoginApi();
  if (hook) {
    hook.setEmail(state.user?.email ?? "");
    hook.open(force);
    return;
  }
  loginError.setAttribute("hidden", "");
  loginError.textContent = "";
  loginEmailInput.value = state.user?.email ?? "";
  loginPasswordInput.value = "";
  loginSubmit.disabled = false;
  if (force) {
    loginModal.classList.add("login-modal--forced");
    if (loginCancel) loginCancel.hidden = true;
  } else {
    loginModal.classList.remove("login-modal--forced");
    if (loginCancel) loginCancel.hidden = false;
  }
  loginModal.showModal();
  loginEmailInput.focus();
}

function hideLoginModal() {
  if (!loginModal) return;
  const hook = getLoginApi();
  if (hook) {
    hook.close();
    return;
  }
  loginModal.classList.remove("login-modal--forced");
  if (loginCancel) loginCancel.hidden = false;
  loginModal.close();
}

if (loginCancel && !getLoginApi()) {
  loginCancel.addEventListener("click", hideLoginModal);
}

if (loginModal) {
  loginModal.addEventListener("cancel", (e) => {
    if (loginModal.classList.contains("login-modal--forced") && !state.user) {
      e.preventDefault();
      loginModal.showModal();
      document.getElementById("login-email")?.focus();
    }
  });
}

async function submitLogin(email, password) {
  try {
    const r = await fetch("/api/auth/login/password", {
      method: "POST",
      headers: { "content-type": "application/json" },
      credentials: "same-origin",
      body: JSON.stringify({ email, password }),
    });
    if (!r.ok) {
      let msg = `login failed (${r.status})`;
      try {
        const body = await r.json();
        if (body && body.error) msg = body.error;
      } catch (_) {}
      const hook = getLoginApi();
      if (hook) hook.showError(msg);
      else {
        loginError.textContent = msg;
        loginError.removeAttribute("hidden");
      }
      return;
    }

    const body = await r.json();
    state.user = body.user;
    state.probed = true;
    hideLoginModal();
    mountShell();
  } catch (err) {
    const hook = getLoginApi();
    if (hook) hook.showError(`network error: ${err}`);
    else {
      loginError.textContent = `network error: ${err}`;
      loginError.removeAttribute("hidden");
    }
  }
}
setLoginSubmitHandler(submitLogin);

if (loginForm && !getLoginApi()) {
  loginForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    loginSubmit.disabled = true;
    loginError.setAttribute("hidden", "");
    loginError.textContent = "";
    await submitLogin(loginEmailInput.value, loginPasswordInput.value);
    loginSubmit.disabled = false;
  });
}

window.addEventListener("nagent:logout", () => {
  unmountShell();
  showLoginModal(true);
});

window.nagentAuth = Object.freeze({
  getUser: () => state.user,
  isProbed: () => state.probed,
  showLoginModal: (force = false) => showLoginModal(force),
  hideLoginModal: () => hideLoginModal(),

  csrfHeaders: () => {
    if (!state.user || !state.user.csrf_token) return undefined;
    return { "x-csrf-token": state.user.csrf_token };
  },
});

probe();
