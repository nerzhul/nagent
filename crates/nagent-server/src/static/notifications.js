const $ = (id) => document.getElementById(id);

let panelOpen = false;

async function apiFetch(path, method = "GET", body = null) {
  const opts = {
    method,
    credentials: "same-origin",
    // The mutating routes sit behind RequireAuth + CSRF: spread the
    // per-session token helper or the POSTs come back 403.
    headers: { Accept: "application/json", ...window.nagentAuth?.csrfHeaders?.() },
  };
  if (body) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const resp = await fetch(path, opts);
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  return resp.json();
}

async function refreshBadge() {
  try {
    const body = await apiFetch("/api/notifications");
    const badge = $("notifications-badge");
    const bell = $("notifications-bell");
    if (badge && bell) {
      if (body.unread > 0) {
        badge.textContent = String(body.unread);
        badge.hidden = false;
      } else {
        badge.hidden = true;
      }
      bell.hidden = false;
    }
  } catch (_e) {
    const bell = $("notifications-bell");
    if (bell) bell.hidden = true;
  }
}

async function renderPanel() {
  const list = $("notifications-list");
  if (!list) return;
  list.textContent = "";
  try {
    const body = await apiFetch("/api/notifications");
    if (!body.data || !body.data.length) {
      const p = document.createElement("li");
      p.className = "notifications-empty";
      p.textContent = "No notifications.";
      list.appendChild(p);
      return;
    }
    for (const n of body.data) {
      const li = document.createElement("li");
      li.className = "notifications-item" + (n.read ? "" : " notifications-item--unread");
      const title = document.createElement("span");
      title.className = "notifications-item-title";
      title.textContent = n.title;
      const bodyEl = document.createElement("span");
      bodyEl.className = "notifications-item-body";
      bodyEl.textContent = n.body;
      const time = document.createElement("span");
      time.className = "notifications-item-time";
      time.textContent = new Date(n.created_at).toLocaleString();
      li.append(title, bodyEl, time);
      if (!n.read) {
        li.addEventListener("click", async () => {
          try {
            await apiFetch(`/api/notifications/${n.id}/read`, "POST");
            li.classList.remove("notifications-item--unread");
            refreshBadge();
          } catch (_e) {}
        });
      }
      list.appendChild(li);
    }
  } catch (_e) {}
}

function togglePanel() {
  const panel = $("notifications-panel");
  const bell = $("notifications-bell");
  if (!panel || !bell) return;
  panelOpen = !panelOpen;
  panel.hidden = !panelOpen;
  bell.setAttribute("aria-expanded", String(panelOpen));
  if (panelOpen) renderPanel();
}

export function initNotifications() {
  const bell = $("notifications-bell");
  if (!bell || bell.__notifWired) return;
  bell.__notifWired = true;
  bell.addEventListener("click", togglePanel);
  $("notifications-close")?.addEventListener("click", togglePanel);
  $("notifications-mark-all")?.addEventListener("click", async () => {
    try {
      await apiFetch("/api/notifications/read-all", "POST");
      renderPanel();
      refreshBadge();
    } catch (_e) {}
  });
  refreshBadge();
  // Poll every 30s for new notifications.
  setInterval(refreshBadge, 30000);
  // Refresh when the activity center changes (reminders, schedule
  // reports, spec stages all dispatch the event).
  document.addEventListener("nagent:activity-changed", refreshBadge);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", initNotifications);
} else {
  initNotifications();
}
window.addEventListener("app-shell-mounted", initNotifications);