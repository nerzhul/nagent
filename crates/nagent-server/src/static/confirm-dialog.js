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
    cancel.addEventListener("click", () => el.close("cancel"));
    ok.addEventListener("click", () => el.close("confirm"));
    document.body.appendChild(el);
    return el;
  }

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
