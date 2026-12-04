(function () {
  let dlg = null;
  let pendingResolve = null;

  function buildDialog() {
    const el = document.createElement("dialog");
    el.className = "confirm-dialog";
    const msg = document.createElement("p");
    msg.className = "confirm-dialog-message";
    const actions = document.createElement("div");
    actions.className = "confirm-dialog-actions";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "ghost";
    cancel.textContent = "Cancel";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "danger";
    ok.textContent = "Confirm";
    actions.append(cancel, ok);
    el.append(msg, actions);
    el.addEventListener("close", () => {
      const r = pendingResolve;
      pendingResolve = null;
      if (r) r(el.returnValue === "confirm");
    });
    el.addEventListener("click", (e) => {
      if (e.target === el) el.close("cancel");
    });
    cancel.addEventListener("click", () => el.close("cancel"));
    ok.addEventListener("click", () => el.close("confirm"));
    document.body.appendChild(el);
    return el;
  }

  let promptDlg = null;
  let promptResolve = null;

  function buildPromptDialog() {
    const el = document.createElement("dialog");
    el.className = "confirm-dialog";
    const msg = document.createElement("p");
    msg.className = "confirm-dialog-message";
    const input = document.createElement("input");
    input.type = "text";
    input.className = "confirm-dialog-input";
    input.autocomplete = "off";
    input.spellcheck = false;
    const actions = document.createElement("div");
    actions.className = "confirm-dialog-actions";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.className = "ghost";
    cancel.textContent = "Cancel";
    const ok = document.createElement("button");
    ok.type = "button";
    ok.className = "primary";
    ok.textContent = "OK";
    actions.append(cancel, ok);
    el.append(msg, input, actions);
    el.addEventListener("close", () => {
      const r = promptResolve;
      promptResolve = null;
      if (r) r(el.returnValue === "ok" ? input.value : null);
    });
    el.addEventListener("click", (e) => {
      if (e.target === el) el.close("cancel");
    });
    cancel.addEventListener("click", () => el.close("cancel"));
    ok.addEventListener("click", () => el.close("ok"));
    input.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); el.close("ok"); }
    });
    document.body.appendChild(el);
    return el;
  }

  window.nagentPrompt = function (message, defaultValue, opts) {
    if (!promptDlg) promptDlg = buildPromptDialog();
    promptDlg.returnValue = "";
    promptDlg.querySelector(".confirm-dialog-message").textContent = String(message);
    const input = promptDlg.querySelector(".confirm-dialog-input");
    input.value = defaultValue != null ? String(defaultValue) : "";
    const ok = promptDlg.querySelector(".confirm-dialog-actions .primary");
    ok.textContent = (opts && opts.confirmLabel) || "OK";
    return new Promise((resolve) => {
      promptResolve = resolve;
      if (typeof promptDlg.showModal === "function" && !promptDlg.open) promptDlg.showModal();
      else if (!promptDlg.open) promptDlg.setAttribute("open", "");
      input.focus();
      input.select();
    });
  };

  window.nagentConfirm = function (message, opts) {
    if (!dlg) dlg = buildDialog();
    dlg.returnValue = "";
    dlg.querySelector(".confirm-dialog-message").textContent = String(message);
    const ok = dlg.querySelector(".confirm-dialog-actions .danger");
    ok.textContent = (opts && opts.confirmLabel) || "Confirm";
    return new Promise((resolve) => {
      pendingResolve = resolve;
      if (typeof dlg.showModal === "function" && !dlg.open) dlg.showModal();
      else if (!dlg.open) dlg.setAttribute("open", "");
    });
  };
})();
