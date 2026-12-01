(function () {
  let dlg = null;
  let pendingResolve = null;
  let closeTimer = null;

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
    el.addEventListener("close", (e) => {
      // First close request: play the exit animation (the
      // `is-closing` class drives the CSS pop-out), then close for
      // real once it has played. `prefers-reduced-motion` collapses
      // the animation to ~0ms so this stays effectively instant.
      if (!el.classList.contains("is-closing")) {
        e.preventDefault();
        el.classList.add("is-closing");
        const finish = () => {
          if (!el.open) return;
          // Detach both callbacks so a later reopen's pop-in
          // animationend cannot trigger this stale finish.
          el.removeEventListener("animationend", finish);
          if (closeTimer) clearTimeout(closeTimer);
          closeTimer = null;
          el.classList.remove("is-closing");
          el.close(el.returnValue);
        };
        el.addEventListener("animationend", finish, { once: true });
        closeTimer = setTimeout(finish, 320); // fallback if animationend never fires
        return;
      }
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
    // Reopening while a previous close animation is still pending:
    // cancel that timer and drop the `is-closing` class so the
    // stale finish cannot close this new prompt.
    if (closeTimer) {
      clearTimeout(closeTimer);
      closeTimer = null;
    }
    dlg.classList.remove("is-closing");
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
