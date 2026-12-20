const SECTION_ID = "chat-integrations";
const LIST_ID = "chat-integrations-list";

import { useApi } from "/static/vue-support.js";
import { mountProbeResults, pushProbeResults, integrationEditor } from "/static/integrations-editor-view.js";
import { githubRepoPicker } from "/static/gh-repo-picker.js";
import { openDrawerRoot, closeDrawerRoot } from "/static/drawer.js";
import { drawers } from "/static/chat-settings-sheet.js";

const SETTINGS_LIST_ID = "settings-integrations-list";
const SETTINGS_SECTION_ID = "settings-integrations";

const api = useApi();

function isAuthed() {
  return !!window.nagentAuth?.getUser?.();
}

function setSectionVisible(visible) {
  const el = document.getElementById(SECTION_ID);
  if (el) el.hidden = !visible;
  const trigger = document.getElementById("chat-env-btn");
  if (!trigger) return;
  if (visible) {
    trigger.removeAttribute("hidden");
  } else {
    trigger.setAttribute("hidden", "");
    drawers.close("env", { restoreFocus: false });
  }
}

async function fetchIntegrations() {
  try {
    const body = await api.get("/api/integrations");
    return body.data || [];
  } catch (e) {
    if (e.status === 401) return null;
    throw e;
  }
}

async function fetchIntegration(id) {
  try {
    return await api.get(`/api/integrations/${encodeURIComponent(id)}`);
  } catch (e) {
    if (e.status === 404) return null;
    throw e;
  }
}

async function renderList() {
  if (!document.getElementById(LIST_ID)) return;
  if (!isAuthed()) {
    setSectionVisible(false);
    document.dispatchEvent(new CustomEvent("integrations-refresh", { detail: { services: null } }));
    return;
  }
  let data = null;
  try {
    data = await fetchIntegrations();
  } catch (e) {
    console.warn("integrations list failed:", e);
    return;
  }
  if (data === null) {
    setSectionVisible(false);
    return;
  }
  setSectionVisible(true);
  document.dispatchEvent(new CustomEvent("integrations-refresh", { detail: { services: data } }));
}

const CALDAV_SERVICE_ID = "caldav";
const PROBE_PATH = "/api/integrations/caldav/probe-calendars";

const PROBE_PATH_EMAIL_IMAP = "/api/integrations/email_imap/probe";
const PROBE_PATH_EMAIL_SMTP = "/api/integrations/email_smtp/probe";
const GITHUB_SERVICE_ID = "github";
const PROBE_PATH_GITHUB = "/api/integrations/github/probe";
const METRICS_SERVICE_ID = "metrics";
const SHORTCUT_SERVICE_ID = "shortcut";
const PROBE_PATH_SHORTCUT = "/api/integrations/shortcut/probe";

const MODAL_SUBTITLES = {
  caldav:
    "Connect your personal calendar (Nextcloud, Radicale, Fastmail, iCloud, …). Read + add events only — edit/delete are out of scope for v1.",
  x_account:
    "Sign in with X to let the assistant read your home timeline (Following / For You). Read-only — the agent never posts, replies, or writes on your behalf.",
  email_imap:
    "Connect your IMAP mailbox so the assistant can list / read / search your messages and mark them as read. App-specific password recommended.",
  email_smtp:
    "Connect your SMTP submission server so the assistant can send mail on your behalf. The `from` address is validated against the server and never picked by the LLM.",
  github:
    "Connect your GitHub account with a personal access token so the assistant can read your repos, issues, PRs and notifications. Read-only — the agent never creates or modifies anything on your behalf.",
  shortcut:
    "Connect your Shortcut (app.shortcut.com) workspace so the assistant can read your backlog, stories, epics, teams and iterations, and create new stories in your default team when you ask in chat. Use \"Connect with Shortcut\" (OAuth) when offered; an API token also works as a fallback.",
};

const SHORTCUT_OAUTH_START = "/api/auth/login/shortcut/start";
const SHORTCUT_OAUTH_DISCONNECT = "/api/auth/login/shortcut/disconnect";

async function shortcutOauthEnabled() {
  try {
    const body = await api.get("/api/features");
    return !!body?.shortcut_oauth;
  } catch {
    return false;
  }
}

async function attachShortcutOauthButtons(form, actions, svc) {
  if (!(await shortcutOauthEnabled())) return;
  const fieldValue = (key) => (svc.fields || []).find((f) => f.key === key)?.value || "";
  const oauthOn = fieldValue("auth_mode") === "oauth";
  const row = document.createElement("div");
  row.className = "chat-integration-oauth-row";
  const connect = document.createElement("button");
  connect.type = "button";
  connect.className = "ghost";
  connect.textContent = oauthOn ? "Reconnect with Shortcut" : "Connect with Shortcut";
  connect.addEventListener("click", () => {
    location.href = SHORTCUT_OAUTH_START;
  });
  row.appendChild(connect);
  if (oauthOn) {
    const disconnect = document.createElement("button");
    disconnect.type = "button";
    disconnect.className = "danger";
    disconnect.textContent = "Disconnect";
    disconnect.addEventListener("click", async () => {
      disconnect.disabled = true;
      try {
        await api.post(SHORTCUT_OAUTH_DISCONNECT);
        document.dispatchEvent(
          new CustomEvent("integrationsupdated", { detail: { service: "shortcut" } }),
        );
        location.reload();
      } catch (e) {
        disconnect.disabled = false;
        alert(`Disconnect failed: ${e.message}`);
      }
    });
    row.appendChild(disconnect);
  }

  const status = document.createElement("span");
  status.className = "chat-integration-oauth-hint";
  if (oauthOn) {
    const expiry = fieldValue("token_expires_at");
    status.textContent = `Connected via OAuth${expiry ? ` — access token expires ${expiry}` : ""}. The API token field below is unused.`;
  } else {
    status.textContent = "OAuth is managed by the redirect flow — no token to paste here.";
  }
  row.appendChild(status);
  markInjected(row);
  form.insertBefore(row, actions);
}

function showShortcutOauthResultBanner() {
  const params = new URLSearchParams(location.search);
  const connected = params.get("shortcut_connected");
  const error = params.get("shortcut_error");
  if (!connected && !error) return;
  params.delete("shortcut_connected");
  params.delete("shortcut_error");
  const qs = params.toString();
  history.replaceState(null, "", location.pathname + (qs ? `?${qs}` : ""));
  const anchor =
    document.getElementById(SETTINGS_LIST_ID) || document.getElementById(LIST_ID);
  if (!anchor || !anchor.parentElement) return;
  const banner = document.createElement("li");
  banner.className = "settings-integrations-banner";
  banner.textContent = connected
    ? "Shortcut connected via OAuth."
    : `Shortcut OAuth connection failed (${error || "unknown error"}).`;
  anchor.parentElement.insertBefore(banner, anchor);
}

function attachShortcutGroupSelect(form) {
  const input = form.querySelector('[data-key="default_team"]');
  if (!input || input.tagName !== "INPUT") return;
  input.type = "hidden";
  const saved = input.value;

  const wrap = input.closest(".chat-integration-field") || input.parentElement;
  wrap.classList.add("sc-group-select-wrap");

  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "sc-group-select-btn ghost";
  btn.setAttribute("aria-haspopup", "listbox");
  btn.setAttribute("aria-expanded", "false");
  const list = document.createElement("div");
  list.className = "sc-group-select-list";
  list.setAttribute("role", "listbox");
  list.hidden = true;
  wrap.appendChild(btn);
  wrap.appendChild(list);

  const iconEl = (g) => {
    if (g.icon_url) {
      const img = document.createElement("img");
      img.className = "sc-group-icon";
      img.src = g.icon_url;
      img.alt = "";
      img.loading = "lazy";
      return img;
    }
    const dot = document.createElement("span");
    dot.className = "sc-group-icon sc-group-icon-fallback";
    dot.textContent = (g.name || "?").trim().charAt(0).toUpperCase() || "?";
    return dot;
  };

  const renderBtn = (g) => {
    btn.replaceChildren();
    if (g) {
      btn.appendChild(iconEl(g));
      const label = document.createElement("span");
      label.textContent = g.name || String(g.id);
      btn.appendChild(label);
    } else {
      const label = document.createElement("span");
      label.textContent = "— choose a group —";
      btn.appendChild(label);
    }
  };

  let groups = [];
  const renderList = () => {
    list.replaceChildren();
    if (!groups.length) {
      const empty = document.createElement("div");
      empty.className = "sc-group-select-empty";
      empty.textContent = "No groups loaded — check the API token above.";
      list.appendChild(empty);
      return;
    }
    for (const g of groups) {
      if (!g || g.id == null) continue;
      const item = document.createElement("button");
      item.type = "button";
      item.className = "sc-group-select-item";
      item.setAttribute("role", "option");
      item.appendChild(iconEl(g));
      const label = document.createElement("span");
      label.className = "sc-group-select-name";
      label.textContent = g.name || String(g.id);
      item.appendChild(label);
      if (g.mention_name) {
        const mention = document.createElement("span");
        mention.className = "sc-group-select-mention";
        mention.textContent = `@${g.mention_name}`;
        item.appendChild(mention);
      }
      item.addEventListener("click", () => {
        input.value = JSON.stringify({ id: g.id, name: g.name || "" });
        renderBtn(g);
        close();
      });
      list.appendChild(item);
    }
  };

  const open = () => {
    list.hidden = false;
    btn.setAttribute("aria-expanded", "true");
  };
  const close = () => {
    list.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };
  btn.addEventListener("click", () => {
    if (list.hidden) {
      renderList();
      open();
    } else {
      close();
    }
  });
  document.addEventListener("click", (e) => {
    if (!list.hidden && !wrap.contains(e.target)) close();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !list.hidden) close();
  });

  const getTypedToken = () =>
    form.querySelector('[data-key="api_token"]')?.value.trim() || "";

  const load = async () => {
    renderBtn(null);
    btn.disabled = true;
    try {
      let loaded = null;
      try {
        const body = await api.get("/api/integrations/shortcut/teams").catch(() => null);
        loaded = (body && body.data && body.data.teams) || [];
      } catch {
      }
      if (!loaded || !loaded.length) {
        const token = getTypedToken();
        if (token) {
          const body = await api.post("/api/integrations/shortcut/probe-teams", { api_token: token }).catch(() => null);
          loaded = (body && body.teams) || [];
        }
      }
      groups = loaded || [];

      if (saved) {
        try {
          const parsed = JSON.parse(saved);
          const match = groups.find((g) => g && g.id === parsed.id);
          renderBtn(match || parsed);
        } catch {
          renderBtn(null);
        }
      } else {
        renderBtn(null);
      }
    } finally {
      btn.disabled = false;
    }
  };
  load();
}

function attachShortcutWorkflowSelect(form) {
  const input = form.querySelector('[data-key="default_workflow"]');
  if (!input || input.tagName !== "INPUT") return;
  input.type = "hidden";
  const saved = input.value;

  const wrap = input.closest(".chat-integration-field") || input.parentElement;
  wrap.classList.add("sc-group-select-wrap");

  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "sc-group-select-btn ghost";
  btn.setAttribute("aria-haspopup", "listbox");
  btn.setAttribute("aria-expanded", "false");
  const list = document.createElement("div");
  list.className = "sc-group-select-list";
  list.setAttribute("role", "listbox");
  list.hidden = true;
  wrap.appendChild(btn);
  wrap.appendChild(list);

  const dotEl = (w) => {
    const dot = document.createElement("span");
    dot.className = "sc-group-icon sc-group-icon-fallback";
    dot.textContent = (w.name || "?").trim().charAt(0).toUpperCase() || "?";
    return dot;
  };

  const renderBtn = (w) => {
    btn.replaceChildren();
    if (w) {
      btn.appendChild(dotEl(w));
      const label = document.createElement("span");
      label.textContent = w.name || String(w.id);
      btn.appendChild(label);
    } else {
      const label = document.createElement("span");
      label.textContent = "— team default workflow —";
      btn.appendChild(label);
    }
  };

  let workflows = [];
  const renderList = () => {
    list.replaceChildren();
    if (!workflows.length) {
      const empty = document.createElement("div");
      empty.className = "sc-group-select-empty";
      empty.textContent = "No workflows loaded — check the API token above.";
      list.appendChild(empty);
      return;
    }
    for (const w of workflows) {
      if (!w || w.id == null) continue;
      const item = document.createElement("button");
      item.type = "button";
      item.className = "sc-group-select-item";
      item.setAttribute("role", "option");
      item.appendChild(dotEl(w));
      const label = document.createElement("span");
      label.className = "sc-group-select-name";
      label.textContent = w.name || String(w.id);
      item.appendChild(label);
      if (w.state_count != null) {
        const count = document.createElement("span");
        count.className = "sc-group-select-mention";
        count.textContent = `${w.state_count} states`;
        item.appendChild(count);
      }
      item.addEventListener("click", () => {
        input.value = JSON.stringify({ id: w.id, name: w.name || "" });
        renderBtn(w);
        close();
      });
      list.appendChild(item);
    }
  };

  const open = () => {
    list.hidden = false;
    btn.setAttribute("aria-expanded", "true");
  };
  const close = () => {
    list.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };
  btn.addEventListener("click", () => {
    if (list.hidden) {
      renderList();
      open();
    } else {
      close();
    }
  });
  document.addEventListener("click", (e) => {
    if (!list.hidden && !wrap.contains(e.target)) close();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !list.hidden) close();
  });

  const getTypedToken = () =>
    form.querySelector('[data-key="api_token"]')?.value.trim() || "";

  const load = async () => {
    renderBtn(null);
    btn.disabled = true;
    try {
      let loaded = null;
      try {
        const body = await api.get("/api/integrations/shortcut/workflows").catch(() => null);
        loaded = (body && body.data && body.data.workflows) || [];
      } catch {
      }
      if (!loaded || !loaded.length) {
        const token = getTypedToken();
        if (token) {
          const body = await api.post("/api/integrations/shortcut/probe-workflows", { api_token: token }).catch(() => null);
          loaded = (body && body.workflows) || [];
        }
      }
      workflows = loaded || [];
      if (saved) {
        try {
          const parsed = JSON.parse(saved);
          const match = workflows.find((w) => w && w.id === parsed.id);
          renderBtn(match || parsed);
        } catch {
          renderBtn(null);
        }
      } else {
        renderBtn(null);
      }
    } finally {
      btn.disabled = false;
    }
  };
  load();
}

function attachShortcutWorkflowStateSelect(form) {
  const input = form.querySelector('[data-key="default_workflow_state"]');
  if (!input || input.tagName !== "INPUT") return;
  input.type = "hidden";
  const saved = input.value;

  const wrap = input.closest(".chat-integration-field") || input.parentElement;
  wrap.classList.add("sc-group-select-wrap");

  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "sc-group-select-btn ghost";
  btn.setAttribute("aria-haspopup", "listbox");
  btn.setAttribute("aria-expanded", "false");
  const list = document.createElement("div");
  list.className = "sc-group-select-list";
  list.setAttribute("role", "listbox");
  list.hidden = true;
  wrap.appendChild(btn);
  wrap.appendChild(list);

  const dotEl = (s) => {
    const dot = document.createElement("span");
    dot.className = "sc-group-icon sc-group-icon-fallback";
    dot.textContent = (s.category || "?").trim().charAt(0).toUpperCase() || "?";
    dot.title = s.category || "";
    return dot;
  };

  const labelOf = (s) => {
    const wf = s.workflow_name ? ` (${s.workflow_name})` : "";
    return `${s.name || String(s.id)}${wf}`;
  };

  const renderBtn = (s) => {
    btn.replaceChildren();
    if (s) {
      btn.appendChild(dotEl(s));
      const label = document.createElement("span");
      label.textContent = labelOf(s);
      btn.appendChild(label);
    } else {
      const label = document.createElement("span");
      label.textContent = "— team default initial state —";
      btn.appendChild(label);
    }
  };

  let states = [];

  const selectedWorkflowId = () => {
    const wfInput = form.querySelector('[data-key="default_workflow"]');
    if (!wfInput || !wfInput.value) return null;
    try {
      const parsed = JSON.parse(wfInput.value);
      return parsed && parsed.id != null ? parsed.id : null;
    } catch {
      return null;
    }
  };
  const renderList = () => {
    list.replaceChildren();
    const wfId = selectedWorkflowId();
    const visible =
      wfId == null ? states : states.filter((s) => s && s.workflow_id === wfId);
    if (!visible.length) {
      const empty = document.createElement("div");
      empty.className = "sc-group-select-empty";
      empty.textContent = wfId == null
        ? "No workflow states loaded — check the API token above."
        : "No states in the selected workflow.";
      list.appendChild(empty);
      return;
    }
    for (const s of visible) {
      if (!s || s.id == null) continue;
      const item = document.createElement("button");
      item.type = "button";
      item.className = "sc-group-select-item";
      item.setAttribute("role", "option");
      item.appendChild(dotEl(s));
      const label = document.createElement("span");
      label.className = "sc-group-select-name";
      label.textContent = labelOf(s);
      item.appendChild(label);
      if (s.category) {
        const cat = document.createElement("span");
        cat.className = "sc-group-select-mention";
        cat.textContent = s.category;
        item.appendChild(cat);
      }
      item.addEventListener("click", () => {
        input.value = JSON.stringify({
          id: s.id,
          name: s.name || "",
          category: s.category || "",
        });
        renderBtn(s);
        close();
      });
      list.appendChild(item);
    }
  };

  const open = () => {
    list.hidden = false;
    btn.setAttribute("aria-expanded", "true");
  };
  const close = () => {
    list.hidden = true;
    btn.setAttribute("aria-expanded", "false");
  };
  btn.addEventListener("click", () => {
    if (list.hidden) {
      renderList();
      open();
    } else {
      close();
    }
  });
  document.addEventListener("click", (e) => {
    if (!list.hidden && !wrap.contains(e.target)) close();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !list.hidden) close();
  });

  const getTypedToken = () =>
    form.querySelector('[data-key="api_token"]')?.value.trim() || "";

  const load = async () => {
    renderBtn(null);
    btn.disabled = true;
    try {
      let loaded = null;
      try {
        const body = await api.get("/api/integrations/shortcut/workflows").catch(() => null);
        loaded = (body && body.data && body.data.states) || [];
      } catch {
      }
      if (!loaded || !loaded.length) {
        const token = getTypedToken();
        if (token) {
          const body = await api.post("/api/integrations/shortcut/probe-workflows", { api_token: token }).catch(() => null);
          loaded = (body && body.states) || [];
        }
      }
      states = loaded || [];

      if (saved) {
        try {
          const parsed = JSON.parse(saved);
          const match = states.find((s) => s && s.id === parsed.id);
          renderBtn(match || parsed);
        } catch {
          renderBtn(null);
        }
      } else {
        renderBtn(null);
      }
    } finally {
      btn.disabled = false;
    }
  };
  load();
}

function attachShortcutTemplatesEditor(form) {
  const field = form.querySelector('[data-key="story_templates"]');
  if (!field || field.tagName !== "INPUT") return;
  const ta = document.createElement("textarea");
  ta.name = field.name;
  ta.dataset.key = field.dataset.key;
  ta.value = field.value || "";
  ta.rows = 6;
  ta.spellcheck = false;
  ta.autocomplete = "off";
  ta.className = "chat-integration-templates";
  field.replaceWith(ta);
}

async function probeCalendars(principalUrl, username, password) {
  const body = await api.post(PROBE_PATH, {
    principal_url: principalUrl,
    username,
    password,
  });
  return Array.isArray(body?.data) ? body.data : [];
}

function renderProbeResults(container, calendars, urlField) {
  if (!container.__probeMounted) {
    container.__probeMounted = true;
    mountProbeResults(container);
  }
  pushProbeResults(container, {
    emptyText: "No calendars found at this URL. Double-check the principal URL and credentials, then try again.",
    items: calendars.map((cal) => ({
      name: cal.display_name || cal.href,
      href: cal.href,
      pickable: true,
    })),
    onPick(href) {
      urlField.value = href;
      urlField.dispatchEvent(new Event("input", { bubbles: true }));
      urlField.focus();
      urlField.select();
    },
  });
}

function attachCalDavDiscover(form, modal) {
  const urlField = form.querySelector('input[data-key="url"]');
  const usernameField = form.querySelector('input[data-key="username"]');
  const passwordField = form.querySelector('input[data-key="password"]');
  if (!urlField || !usernameField || !passwordField) return;

  const urlGroup = urlField.parentElement;
  if (!urlGroup || !urlGroup.classList.contains("chat-integration-input-group")) {
    return;
  }
  const discoverBtn = document.createElement("button");
  discoverBtn.type = "button";
  discoverBtn.className = "ghost";
  discoverBtn.textContent = "Discover";
  urlGroup.appendChild(discoverBtn);

  const discoverStatus = document.createElement("span");
  discoverStatus.className = "chat-integration-discover-status";
  discoverStatus.setAttribute("role", "status");
  discoverStatus.setAttribute("aria-live", "polite");
  const results = document.createElement("div");
  results.className = "chat-integration-probe-results";
  urlField.closest(".chat-integration-field").append(
    discoverStatus,
    results,
  );

  discoverBtn.addEventListener("click", async () => {
    discoverBtn.disabled = true;
    discoverStatus.textContent = "Probing…";
    discoverStatus.dataset.state = "pending";
    results.replaceChildren();
    try {
      const calendars = await probeCalendars(
        urlField.value.trim(),
        usernameField.value,
        passwordField.value,
      );
      discoverStatus.textContent = calendars.length
        ? `Found ${calendars.length} calendar(s).`
        : "No calendars found.";
      discoverStatus.dataset.state = calendars.length ? "ok" : "empty";
      renderProbeResults(results, calendars, urlField);
    } catch (e) {
      console.error("caldav probe failed:", e);
      discoverStatus.textContent = `Probe failed: ${e.message}`;
      discoverStatus.dataset.state = "error";
    } finally {
      discoverBtn.disabled = false;
    }
  });
}

async function probeEmail(path, payload) {
  return await api.post(path, payload);
}

const EMAIL_DEFAULT_PORTS = {
  email_imap: { implicit: 993, starttls: 143, none: 143 },
  email_smtp: { implicit: 465, starttls: 587, none: 587 },
};

const EMAIL_KNOWN_PORTS = Object.fromEntries(
  Object.entries(EMAIL_DEFAULT_PORTS).map(([proto, by_mode]) => [
    proto,
    new Set(Object.values(by_mode)),
  ]),
);

function attachEmailPortAutofill(form, serviceId) {
  const tls = form.querySelector('[data-key="tls_mode"]');
  const port = form.querySelector('[data-key="port"]');
  if (!tls || !port) return;
  const known = EMAIL_KNOWN_PORTS[serviceId];
  const defaults = EMAIL_DEFAULT_PORTS[serviceId];
  if (!known || !defaults) return;
  tls.addEventListener("change", () => {
    const current = parseInt(port.value, 10);
    const mode = tls.value;
    const def = defaults[mode];
    if (def === undefined) return;
    if (!Number.isFinite(current) || known.has(current)) {
      port.value = String(def);
    }
  });
}

function attachEmailTestButton(form, modal, actions, serviceId) {
  const field = (key) => form.querySelector(`[data-key="${key}"]`);
  const host = field("host");
  const port = field("port");
  const username = field("username");
  const password = field("password");
  const tlsMode = field("tls_mode");
  const fromAddress = field("from_address");
  if (!host || !port || !username || !password || !tlsMode) return;

  if (!actions) {
    console.warn("attachEmailTestButton: missing actions element");
    return;
  }

  const cancelBtn = actions.querySelector('[data-action="cancel"]');
  const testBtn = document.createElement("button");
  testBtn.type = "button";
  testBtn.className = "ghost";
  testBtn.textContent = "Test connection";
  markInjected(testBtn);
  if (cancelBtn) {
    actions.insertBefore(testBtn, cancelBtn);
  } else {
    actions.appendChild(testBtn);
  }

  let probePanel = null;
  let status = null;
  let results = null;
  const ensureProbePanel = () => {
    if (probePanel) return { status, results };
    probePanel = document.createElement("div");
    probePanel.className = "chat-integration-probe-panel";
    markInjected(probePanel);
    probePanel.setAttribute("role", "group");
    probePanel.setAttribute("aria-label", "Test connection status");
    status = document.createElement("p");
    status.className = "chat-integration-discover-status";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    results = document.createElement("div");
    results.className = "chat-integration-probe-results";
    probePanel.append(status, results);
    actions.parentNode.insertBefore(probePanel, actions);
    return { status, results };
  };

  const path =
    serviceId === "email_smtp" ? PROBE_PATH_EMAIL_SMTP : PROBE_PATH_EMAIL_IMAP;
  const label = serviceId === "email_smtp" ? "SMTP" : "IMAP";

  testBtn.addEventListener("click", async () => {
    testBtn.disabled = true;
    const panel = ensureProbePanel();
    panel.status.textContent = `Testing ${label} connection…`;
    panel.status.dataset.state = "pending";
    panel.results.replaceChildren();

    const portNum = parseInt(port.value, 10);
    if (!host.value.trim() || !Number.isFinite(portNum) || portNum <= 0) {
      testBtn.disabled = false;
      panel.status.textContent = "Please fill in host and port first.";
      panel.status.dataset.state = "error";
      return;
    }
    const payload = {
      host: host.value.trim(),
      port: portNum,
      username: username.value,
      password: password.value,
      tls_mode: tlsMode.value,
    };
    if (serviceId === "email_smtp") {
      if (!fromAddress || !fromAddress.value.trim()) {
        testBtn.disabled = false;
        panel.status.textContent = "Please fill in the From address first.";
        panel.status.dataset.state = "error";
        return;
      }
      payload.from_address = fromAddress.value.trim();
    }
    try {
      const body = await probeEmail(path, payload);
      panel.status.dataset.state = "ok";
      if (serviceId === "email_imap") {
        const mailboxes = body?.data?.mailboxes || body?.mailboxes || [];
        const count = Array.isArray(mailboxes) ? mailboxes.length : 0;
        panel.status.textContent =
          `IMAP probe succeeded — found ${count} mailbox${count === 1 ? "" : "es"} on the server.`;
        renderProbeMailboxList(panel.results, mailboxes);
      } else {
        panel.status.textContent = "SMTP probe succeeded — the relay accepted the From address.";
        panel.results.replaceChildren();
      }
    } catch (e) {
      console.error(`${label} probe failed:`, e);
      panel.status.textContent = `Probe failed: ${e.message}`;
      panel.status.dataset.state = "error";
      panel.results.replaceChildren();
    } finally {
      testBtn.disabled = false;
    }
  });
}

function renderProbeMailboxList(container, mailboxes) {
  if (!container.__probeMounted) {
    container.__probeMounted = true;
    mountProbeResults(container);
  }
  const list = Array.isArray(mailboxes) ? mailboxes : [];
  pushProbeResults(container, {
    emptyText: "The server returned no mailboxes.",
    items: list.map((mb) => ({
      name: mb.name || "(unnamed)",
      meta: typeof mb.total === "number" && mb.total >= 0 ? `${mb.total} message${mb.total === 1 ? "" : "s"}` : null,
      pickable: false,
    })),
  });
}

async function probeGithub(personalAccessToken) {
  return await api.post(PROBE_PATH_GITHUB, { personal_access_token: personalAccessToken });
}

function attachGithubReposPickerButton(form) {
  const field = form.querySelector('[data-key="dashboard_repos"]');
  if (!field) return;
  field.type = "hidden";
  const wrap = field.closest(".chat-integration-field");
  const row = document.createElement("div");
  row.className = "gh-repo-picker-row";
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "ghost";
  btn.textContent = "Choose repositories…";
  btn.addEventListener("click", () => {
    githubRepoPicker.open();
  });
  row.appendChild(btn);
  markInjected(row);
  if (wrap && wrap.parentNode) {
    wrap.parentNode.insertBefore(row, wrap.nextSibling);
  } else {
    form.appendChild(row);
  }
}

const GITHUB_ACCOUNTS_PATH = "/api/integrations/github/accounts";
const GITHUB_PROBE_ORGS_PATH = "/api/integrations/github/probe-orgs";
const GITHUB_OWNERS_PATH = "/api/integrations/github/owners";
const METRICS_ENDPOINTS_PATH = "/api/integrations/metrics/endpoints";

async function fetchGithubOwnerOrgLogins(account) {
  const body = await githubAccountsApi(
    `${GITHUB_OWNERS_PATH}?account=${encodeURIComponent(account)}`,
    { method: "GET" },
  );
  const owners = (body && body.data && body.data.owners) || [];
  return owners
    .filter((o) => o && o.via !== "self" && typeof o.login === "string")
    .map((o) => o.login);
}

function renderOrgCheckboxes(container, available, selected, onChange) {
  container.replaceChildren();
  const selectedLower = new Set((selected || []).map((s) => s.toLowerCase()));
  if (!available.length) {
    const small = document.createElement("small");
    small.textContent = "No organizations visible with this token.";
    container.appendChild(small);
    onChange([]);
    return;
  }
  const boxes = [];
  const emit = () => onChange(boxes.filter((b) => b.checked).map((b) => b.dataset.org));
  for (const login of available) {
    const label = document.createElement("label");
    label.className = "gh-org-option";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = selectedLower.has(login.toLowerCase());
    cb.dataset.org = login;
    cb.addEventListener("change", emit);
    boxes.push(cb);
    label.append(cb, document.createTextNode(` ${login}`));
    container.appendChild(label);
  }
  emit();
}

async function githubAccountsApi(path, options) {
  return await api.request(path, options);
}

async function fetchGithubAccounts() {
  return await githubAccountsApi(GITHUB_ACCOUNTS_PATH, { method: "GET" });
}

function attachGithubAccountsSection(form, actions, _svc) {
  const defaultInput = form.querySelector('[data-key="default_account"]');
  const defaultSelect = document.createElement("select");
  defaultSelect.name = "default_account";
  defaultSelect.dataset.key = "default_account";
  defaultSelect.autocomplete = "off";
  if (defaultInput && defaultInput.closest(".chat-integration-field")) {
    defaultInput.replaceWith(defaultSelect);
    if (!defaultInput.value) {
    } else {
      defaultSelect.dataset.saved = defaultInput.value;
    }
  } else {
    form.appendChild(defaultSelect);
  }
  if (window.nagentCombo) window.nagentCombo.enhance(defaultSelect, { filter: true });

  const defaultOrgsInput = form.querySelector('[data-key="default_orgs"]');
  let defaultOrgsHidden = null;
  if (defaultOrgsInput && defaultOrgsInput.closest(".chat-integration-field")) {
    defaultOrgsHidden = document.createElement("input");
    defaultOrgsHidden.type = "hidden";
    defaultOrgsHidden.name = "default_orgs";
    defaultOrgsHidden.dataset.key = "default_orgs";
    defaultOrgsHidden.value = defaultOrgsInput.value || "[]";
    defaultOrgsInput.replaceWith(defaultOrgsHidden);
  }

  const section = document.createElement("div");
  section.className = "chat-integration-field gh-accounts-section";
  markInjected(section);
  const heading = document.createElement("span");
  heading.textContent = "Connected accounts (extra tokens)";
  section.appendChild(heading);
  const hint = document.createElement("small");
  hint.textContent =
    "Extra GitHub tokens (e.g. client orgs) live here as named accounts. " +
    "Tokens are write-only and never displayed again.";
  section.appendChild(hint);
  const list = document.createElement("ul");
  list.className = "gh-accounts-list";
  section.appendChild(list);

  const addRow = document.createElement("div");
  addRow.className = "gh-accounts-add";
  const nameInput = document.createElement("input");
  nameInput.type = "text";
  nameInput.placeholder = "account name (e.g. client-a)";
  nameInput.autocomplete = "off";
  nameInput.pattern = "[a-z0-9][a-z0-9-_]{0,31}";
  nameInput.title = "Lowercase letters, digits, dashes, underscores; max 32 chars; \"default\" is reserved";
  const tokenInput = document.createElement("input");
  tokenInput.type = "password";
  tokenInput.placeholder = "ghp_… personal access token";
  tokenInput.autocomplete = "new-password";
  const loadOrgsBtn = document.createElement("button");
  loadOrgsBtn.type = "button";
  loadOrgsBtn.className = "ghost";
  loadOrgsBtn.textContent = "Load orgs";
  loadOrgsBtn.title = "List the organizations this token can see (GET /user/orgs)";
  const addBtn = document.createElement("button");
  addBtn.type = "button";
  addBtn.className = "ghost";
  addBtn.textContent = "Add account";
  addRow.appendChild(nameInput);
  addRow.appendChild(tokenInput);
  addRow.appendChild(loadOrgsBtn);
  addRow.appendChild(addBtn);
  section.appendChild(addRow);

  const addOrgsBox = document.createElement("div");
  addOrgsBox.className = "gh-org-picker";
  section.appendChild(addOrgsBox);
  let addOrgsAvailable = [];
  const addOrgsSelected = new Set();

  loadOrgsBtn.addEventListener("click", async () => {
    const token = tokenInput.value;
    if (!token) {
      setStatus("Enter a token first to load its organizations.", "error");
      return;
    }
    loadOrgsBtn.disabled = true;
    setStatus("Loading organizations…", "pending");
    try {
      const body = await githubAccountsApi(GITHUB_PROBE_ORGS_PATH, {
        method: "POST",
        body: { token },
      });
      addOrgsAvailable = (body.orgs || []).map((o) => o.login).filter(Boolean);
      addOrgsSelected.clear();
      renderOrgCheckboxes(addOrgsBox, addOrgsAvailable, [], (picked) => {
        addOrgsSelected.clear();
        for (const p of picked) addOrgsSelected.add(p);
      });
      setStatus(
        addOrgsAvailable.length
          ? `Loaded ${addOrgsAvailable.length} org(s) — tick the ones this account should serve.`
          : "This token sees no organization.",
        "ok",
      );
    } catch (e) {
      setStatus(e.message, "error");
    } finally {
      loadOrgsBtn.disabled = false;
    }
  });

  const status = document.createElement("p");
  status.className = "prs-status";
  status.setAttribute("role", "status");
  section.appendChild(status);

  function setStatus(message, state) {
    status.textContent = message || "";
    status.dataset.state = state || "";
  }

  function renderDefaultSelect(data) {
    const accounts = (data && data.accounts) || [];
    const saved = defaultSelect.dataset.saved || (data && data.default_account) || "default";
    defaultSelect.replaceChildren();
    for (const acc of accounts) {
      const opt = document.createElement("option");
      opt.value = acc.name;
      opt.textContent = acc.name === "default" ? "default (personal token)" : acc.name;
      defaultSelect.appendChild(opt);
    }
    defaultSelect.value = accounts.some((a) => a.name === saved) ? saved : "default";
    delete defaultSelect.dataset.saved;
  }

  async function renderAccounts() {
    try {
      const data = await fetchGithubAccounts();
      renderDefaultSelect(data);
      const accounts = (data && data.accounts) || [];
      list.replaceChildren();
      for (const acc of accounts) {
        const li = document.createElement("li");
        li.className = "gh-accounts-row";
        const top = document.createElement("div");
        top.className = "gh-accounts-row-top";
        const label = document.createElement("span");
        label.className = "gh-accounts-label";
        const nameStrong = document.createElement("strong");
        nameStrong.textContent = acc.name;
        label.appendChild(nameStrong);
        if (acc.username) {
          const at = document.createElement("span");
          at.textContent = ` @${acc.username}`;
          label.appendChild(at);
        }
        if (acc.scopes) {
          const scopes = document.createElement("code");
          scopes.textContent = ` ${acc.scopes}`;
          label.appendChild(scopes);
        }
        if (acc.is_default) {
          const badge = document.createElement("span");
          badge.className = "prs-state";
          badge.dataset.state = "default";
          badge.textContent = "default";
          label.appendChild(badge);
        }
        if (acc.orgs && acc.orgs.length) {
          const orgsSpan = document.createElement("span");
          orgsSpan.className = "gh-accounts-orgs";
          for (const org of acc.orgs) {
            const badge = document.createElement("span");
            badge.className = "gh-accounts-org-badge";
            badge.textContent = org;
            orgsSpan.appendChild(badge);
          }
          label.appendChild(orgsSpan);
        }
        top.appendChild(label);
        li.appendChild(top);

        const orgsEditor = document.createElement("div");
        orgsEditor.className = "gh-org-picker";
        orgsEditor.hidden = true;
        const editOrgsBtn = document.createElement("button");
        editOrgsBtn.type = "button";
        editOrgsBtn.className = "ghost";
        editOrgsBtn.textContent = "Edit orgs";
        let picked = [...(acc.orgs || [])];
        editOrgsBtn.addEventListener("click", async () => {
          if (!orgsEditor.hidden) {
            orgsEditor.hidden = true;
            editOrgsBtn.textContent = "Edit orgs";
            return;
          }
          editOrgsBtn.disabled = true;
          setStatus(`Loading organizations for \`${acc.name}\`…`, "pending");
          try {
            const available = await fetchGithubOwnerOrgLogins(acc.name);
            renderOrgCheckboxes(orgsEditor, available, acc.orgs || [], (p) => {
              picked = p;
              if (acc.name === "default" && defaultOrgsHidden) {
                defaultOrgsHidden.value = JSON.stringify(p);
              }
            });
            orgsEditor.hidden = false;
            editOrgsBtn.textContent = "Hide orgs";
            setStatus("", "");
          } catch (e) {
            setStatus(e.message, "error");
          } finally {
            editOrgsBtn.disabled = false;
          }
        });
        let saveOrgsBtn = null;
        if (acc.name !== "default") {
          saveOrgsBtn = document.createElement("button");
          saveOrgsBtn.type = "button";
          saveOrgsBtn.className = "ghost";
          saveOrgsBtn.textContent = "Save orgs";
          saveOrgsBtn.addEventListener("click", async () => {
            saveOrgsBtn.disabled = true;
            try {
              await githubAccountsApi(GITHUB_ACCOUNTS_PATH, {
                method: "POST",
                body: { name: acc.name, orgs: picked },
              });
              acc.orgs = picked;
              setStatus(`Saved orgs for \`${acc.name}\`.`, "ok");
              await renderAccounts();
            } catch (e) {
              setStatus(e.message, "error");
              saveOrgsBtn.disabled = false;
            }
          });
        }
        li.appendChild(orgsEditor);
        const orgsControls = document.createElement("div");
        orgsControls.className = "gh-accounts-row-controls";
        orgsControls.appendChild(editOrgsBtn);
        if (saveOrgsBtn) orgsControls.appendChild(saveOrgsBtn);
        if (acc.name === "default" && defaultOrgsHidden) {
          const note = document.createElement("span");
          note.className = "gh-accounts-note";
          note.textContent = "Saved with the form's Save button.";
          orgsControls.appendChild(note);
        }
        li.appendChild(orgsControls);

        const controls = document.createElement("div");
        controls.className = "gh-accounts-row-controls";
        if (acc.name === "default") {
          const note = document.createElement("span");
          note.className = "gh-accounts-note";
          note.textContent = "Token = the personal access token field above.";
          controls.appendChild(note);
        } else {
          const editToken = document.createElement("input");
          editToken.type = "password";
          editToken.placeholder = "new token (write-only)";
          editToken.autocomplete = "new-password";
          editToken.className = "gh-accounts-token";
          const saveBtn = document.createElement("button");
          saveBtn.type = "button";
          saveBtn.className = "ghost";
          saveBtn.textContent = "Update token";
          saveBtn.addEventListener("click", async () => {
            if (!editToken.value) {
              setStatus("Enter a new token first.", "error");
              return;
            }
            saveBtn.disabled = true;
            try {
              await githubAccountsApi(GITHUB_ACCOUNTS_PATH, {
                method: "POST",
                body: { name: acc.name, token: editToken.value },
              });
              editToken.value = "";
              setStatus(`Updated token for \`${acc.name}\`.`, "ok");
              await renderAccounts();
            } catch (e) {
              setStatus(e.message, "error");
            } finally {
              saveBtn.disabled = false;
            }
          });
          controls.appendChild(editToken);
          controls.appendChild(saveBtn);

          const removeBtn = document.createElement("button");
          removeBtn.type = "button";
          removeBtn.className = "danger";
          removeBtn.textContent = "Remove";
          removeBtn.addEventListener("click", async () => {
            if (!(await window.nagentConfirm(`Remove the GitHub account \`${acc.name}\`?`))) return;
            removeBtn.disabled = true;
            try {
              await githubAccountsApi(
                `${GITHUB_ACCOUNTS_PATH}/${encodeURIComponent(acc.name)}`,
                { method: "DELETE" },
              );
              setStatus(`Removed \`${acc.name}\`.`, "ok");
              await renderAccounts();
            } catch (e) {
              setStatus(e.message, "error");
              removeBtn.disabled = false;
            }
          });
          controls.appendChild(removeBtn);
        }
        li.appendChild(controls);
        list.appendChild(li);
      }
      if (!accounts.length) {
        const li = document.createElement("li");
        li.textContent = "No accounts yet.";
        list.appendChild(li);
      }
    } catch (e) {
      setStatus(e.message, "error");
    }
  }

  addBtn.addEventListener("click", async () => {
    const name = nameInput.value.trim();
    const token = tokenInput.value;
    if (!name || !token) {
      setStatus("Both an account name and a token are required.", "error");
      return;
    }
    addBtn.disabled = true;
    try {
      const body = { name, token };

      if (addOrgsAvailable.length) body.orgs = [...addOrgsSelected];
      await githubAccountsApi(GITHUB_ACCOUNTS_PATH, {
        method: "POST",
        body,
      });
      nameInput.value = "";
      tokenInput.value = "";
      addOrgsBox.replaceChildren();
      addOrgsAvailable = [];
      addOrgsSelected.clear();
      setStatus(`Added \`${name}\`.`, "ok");
      await renderAccounts();
    } catch (e) {
      setStatus(e.message, "error");
    } finally {
      addBtn.disabled = false;
    }
  });

  form.insertBefore(section, actions);
  renderAccounts();
}

async function fetchMetricsEndpoints() {
  return await api.request(METRICS_ENDPOINTS_PATH, { method: "GET" });
}

function attachMetricsEndpointsSection(form, actions, _svc) {
  const defaultInput = form.querySelector('[data-key="default_endpoint"]');
  const defaultSelect = document.createElement("select");
  defaultSelect.name = "default_endpoint";
  defaultSelect.dataset.key = "default_endpoint";
  defaultSelect.autocomplete = "off";
  if (defaultInput && defaultInput.closest(".chat-integration-field")) {
    defaultInput.replaceWith(defaultSelect);
    if (defaultInput.value) {
      defaultSelect.dataset.saved = defaultInput.value;
    }
  } else {
    form.appendChild(defaultSelect);
  }
  if (window.nagentCombo) window.nagentCombo.enhance(defaultSelect, { filter: true });

  const section = document.createElement("div");
  section.className = "chat-integration-field gh-accounts-section";
  markInjected(section);
  const heading = document.createElement("span");
  heading.textContent = "Metrics endpoints";
  section.appendChild(heading);
  const hint = document.createElement("small");
  hint.textContent =
    "Named Prometheus / VictoriaMetrics endpoints queried read-only by the assistant. " +
    "Certificates and keys are write-only and never displayed again.";
  section.appendChild(hint);
  const list = document.createElement("ul");
  list.className = "gh-accounts-list";
  section.appendChild(list);

  const status = document.createElement("p");
  status.className = "prs-status";
  status.setAttribute("role", "status");
  section.appendChild(status);

  function setStatus(message, state) {
    status.textContent = message || "";
    status.dataset.state = state || "";
  }

  function pemField(label, placeholder) {
    const wrap = document.createElement("label");
    wrap.className = "gh-metrics-pem";
    const span = document.createElement("span");
    span.textContent = label;
    const area = document.createElement("textarea");
    area.rows = 3;
    area.placeholder = placeholder;
    area.autocomplete = "off";
    area.spellcheck = false;
    wrap.append(span, area);
    return { wrap, area };
  }

  function parseAllowlist(raw) {
    return raw.split(",").map((h) => h.trim()).filter(Boolean);
  }

  function renderDefaultSelect(data) {
    const endpoints = (data && data.endpoints) || [];
    const saved = defaultSelect.dataset.saved || "";
    defaultSelect.replaceChildren();
    const baseOption = document.createElement("option");
    baseOption.value = "";
    baseOption.textContent = "Default endpoint (base URL field)";
    defaultSelect.appendChild(baseOption);
    for (const ep of endpoints) {
      const opt = document.createElement("option");
      opt.value = ep.name;
      opt.textContent = ep.name;
      defaultSelect.appendChild(opt);
    }
    defaultSelect.value = endpoints.some((a) => a.name === saved) ? saved : "";
    delete defaultSelect.dataset.saved;
  }

  async function renderEndpoints() {
    try {
      const data = await fetchMetricsEndpoints();
      renderDefaultSelect(data);
      const endpoints = (data && data.endpoints) || [];
      list.replaceChildren();
      for (const ep of endpoints) {
        const li = document.createElement("li");
        li.className = "gh-accounts-row";
        const top = document.createElement("div");
        top.className = "gh-accounts-row-top";
        const label = document.createElement("span");
        label.className = "gh-accounts-label";
        const nameStrong = document.createElement("strong");
        nameStrong.textContent = ep.name;
        label.appendChild(nameStrong);
        const urlCode = document.createElement("code");
        urlCode.textContent = ` ${ep.base_url}`;
        label.appendChild(urlCode);
        for (const h of ep.host_allowlist || []) {
          const badge = document.createElement("span");
          badge.className = "gh-accounts-org-badge";
          badge.textContent = h;
          label.appendChild(badge);
        }
        const tlsParts = [];
        if (ep.has_client_key) tlsParts.push("client key");
        if (ep.has_client_cert) tlsParts.push("client cert");
        if (ep.has_ca_cert) tlsParts.push("CA");
        if (tlsParts.length) {
          const tls = document.createElement("span");
          tls.className = "gh-accounts-org-badge";
          tls.textContent = `mTLS: ${tlsParts.join(", ")}`;
          label.appendChild(tls);
        }
        top.appendChild(label);
        li.appendChild(top);

        const editor = document.createElement("div");
        editor.className = "gh-org-picker";
        editor.hidden = true;
        const baseUrlEdit = document.createElement("input");
        baseUrlEdit.type = "url";
        baseUrlEdit.placeholder = "base URL";
        baseUrlEdit.autocomplete = "off";
        const allowlistEdit = document.createElement("input");
        allowlistEdit.placeholder = "host allowlist (comma-separated)";
        allowlistEdit.autocomplete = "off";
        const certEdit = pemField("Client certificate PEM", "leave empty to keep the saved value");
        const keyEdit = pemField("Client key PEM", "leave empty to keep the saved value");
        const caEdit = pemField("CA certificate PEM", "leave empty to keep the saved value");
        editor.append(baseUrlEdit, allowlistEdit, certEdit.wrap, keyEdit.wrap, caEdit.wrap);
        const editBtn = document.createElement("button");
        editBtn.type = "button";
        editBtn.className = "ghost";
        editBtn.textContent = "Edit";
        editBtn.addEventListener("click", () => {
          editor.hidden = !editor.hidden;
          editBtn.textContent = editor.hidden ? "Edit" : "Hide";
          if (!editor.hidden) {
            baseUrlEdit.value = ep.base_url || "";
            allowlistEdit.value = (ep.host_allowlist || []).join(", ");
          }
        });
        const saveBtn = document.createElement("button");
        saveBtn.type = "button";
        saveBtn.className = "ghost";
        saveBtn.textContent = "Save";
        saveBtn.addEventListener("click", async () => {
          saveBtn.disabled = true;
          try {
            const body = {
              name: ep.name,
              base_url: baseUrlEdit.value.trim(),
              host_allowlist: parseAllowlist(allowlistEdit.value),
            };
            if (certEdit.area.value.trim()) body.client_cert = certEdit.area.value;
            if (keyEdit.area.value.trim()) body.client_key = keyEdit.area.value;
            if (caEdit.area.value.trim()) body.ca_cert = caEdit.area.value;
            await api.request(METRICS_ENDPOINTS_PATH, { method: "POST", body });
            certEdit.area.value = "";
            keyEdit.area.value = "";
            caEdit.area.value = "";
            editor.hidden = true;
            editBtn.textContent = "Edit";
            setStatus(`Saved \`${ep.name}\`.`, "ok");
            await renderEndpoints();
          } catch (e) {
            setStatus(e.message, "error");
          } finally {
            saveBtn.disabled = false;
          }
        });
        const removeBtn = document.createElement("button");
        removeBtn.type = "button";
        removeBtn.className = "danger";
        removeBtn.textContent = "Remove";
        removeBtn.addEventListener("click", async () => {
          if (!(await window.nagentConfirm(`Remove the metrics endpoint \`${ep.name}\`?`))) return;
          removeBtn.disabled = true;
          try {
            await api.request(`${METRICS_ENDPOINTS_PATH}/${encodeURIComponent(ep.name)}`, {
              method: "DELETE",
            });
            setStatus(`Removed \`${ep.name}\`.`, "ok");
            await renderEndpoints();
          } catch (e) {
            setStatus(e.message, "error");
            removeBtn.disabled = false;
          }
        });
        const controls = document.createElement("div");
        controls.className = "gh-accounts-row-controls";
        controls.append(editBtn, saveBtn, removeBtn);
        li.append(editor, controls);
        list.appendChild(li);
      }
      if (!endpoints.length) {
        const li = document.createElement("li");
        li.textContent = "No endpoints yet.";
        list.appendChild(li);
      }
    } catch (e) {
      setStatus(e.message, "error");
    }
  }

  const addRow = document.createElement("div");
  addRow.className = "gh-accounts-add";
  const nameInput = document.createElement("input");
  nameInput.type = "text";
  nameInput.placeholder = "endpoint name (e.g. prod)";
  nameInput.autocomplete = "off";
  nameInput.pattern = "[a-z0-9][a-z0-9-_]{0,31}";
  nameInput.title = "Lowercase letters, digits, dashes, underscores; max 32 chars; \"default\" is reserved";
  const baseUrlInput = document.createElement("input");
  baseUrlInput.type = "url";
  baseUrlInput.placeholder = "https://victoria.example.com:8428";
  baseUrlInput.autocomplete = "off";
  const allowlistInput = document.createElement("input");
  allowlistInput.type = "text";
  allowlistInput.placeholder = "host allowlist (comma-separated, optional)";
  allowlistInput.autocomplete = "off";
  const certAdd = pemField("Client certificate PEM (optional)", "-----BEGIN CERTIFICATE-----");
  const keyAdd = pemField("Client key PEM (optional)", "-----BEGIN PRIVATE KEY-----");
  const caAdd = pemField("CA certificate PEM (optional)", "-----BEGIN CERTIFICATE-----");
  const addBtn = document.createElement("button");
  addBtn.type = "button";
  addBtn.className = "ghost";
  addBtn.textContent = "Add endpoint";
  addRow.append(
    nameInput,
    baseUrlInput,
    allowlistInput,
    certAdd.wrap,
    keyAdd.wrap,
    caAdd.wrap,
    addBtn,
  );
  section.appendChild(addRow);

  addBtn.addEventListener("click", async () => {
    const name = nameInput.value.trim();
    const base_url = baseUrlInput.value.trim();
    if (!name || !base_url) {
      setStatus("Both an endpoint name and a base URL are required.", "error");
      return;
    }
    addBtn.disabled = true;
    try {
      const body = {
        name,
        base_url,
        host_allowlist: parseAllowlist(allowlistInput.value),
      };
      if (certAdd.area.value.trim()) body.client_cert = certAdd.area.value;
      if (keyAdd.area.value.trim()) body.client_key = keyAdd.area.value;
      if (caAdd.area.value.trim()) body.ca_cert = caAdd.area.value;
      await api.request(METRICS_ENDPOINTS_PATH, { method: "POST", body });
      nameInput.value = "";
      baseUrlInput.value = "";
      allowlistInput.value = "";
      certAdd.area.value = "";
      keyAdd.area.value = "";
      caAdd.area.value = "";
      setStatus(`Added \`${name}\`.`, "ok");
      await renderEndpoints();
    } catch (e) {
      setStatus(e.message, "error");
    } finally {
      addBtn.disabled = false;
    }
  });

  form.insertBefore(section, actions);
  renderEndpoints();
}

async function probeShortcut(apiToken, username, accessToken) {
  return await api.post(
    PROBE_PATH_SHORTCUT,
    accessToken
      ? { access_token: accessToken, username: username || undefined }
      : { api_token: apiToken, username: username || undefined },
  );
}

function attachShortcutTestButton(form, actions) {
  const tokenField = form.querySelector('[data-key="api_token"]');
  const oauthTokenField = form.querySelector('[data-key="access_token"]');
  const usernameField = form.querySelector('[data-key="username"]');
  if (!tokenField || !usernameField || !actions) return null;

  const cancelBtn = actions.querySelector('[data-action="cancel"]');
  const testBtn = document.createElement("button");
  testBtn.type = "button";
  testBtn.className = "ghost";
  testBtn.textContent = "Test connection";
  markInjected(testBtn);
  if (cancelBtn) {
    actions.insertBefore(testBtn, cancelBtn);
  } else {
    actions.appendChild(testBtn);
  }

  let probePanel = null;
  let status = null;
  const ensureProbePanel = () => {
    if (probePanel) return status;
    probePanel = document.createElement("div");
    probePanel.className = "chat-integration-probe-panel";
    markInjected(probePanel);
    probePanel.setAttribute("role", "group");
    probePanel.setAttribute("aria-label", "Test connection status");
    status = document.createElement("p");
    status.className = "chat-integration-discover-status";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    probePanel.appendChild(status);
    actions.parentNode.insertBefore(probePanel, actions);
    return status;
  };

  testBtn.addEventListener("click", async () => {
    testBtn.disabled = true;
    const statusEl = ensureProbePanel();
    statusEl.textContent = "Testing Shortcut connection…";
    statusEl.dataset.state = "pending";
    const token = tokenField.value.trim();
    const oauthToken = oauthTokenField?.value.trim() || "";
    if (!token && !oauthToken) {
      testBtn.disabled = false;
      statusEl.textContent = "Please fill in the API token (or OAuth access token) first.";
      statusEl.dataset.state = "error";
      return;
    }
    try {
      const body = await probeShortcut(token, usernameField.value.trim(), oauthToken || null);
      statusEl.dataset.state = "ok";
      const name = body.name ? ` — ${body.name}` : "";
      statusEl.textContent = `Connected as @${body.mention_name}${name}.`;
      if (!usernameField.value) {
        usernameField.value = body.mention_name;
        usernameField.dispatchEvent(new Event("input", { bubbles: true }));
      }
    } catch (e) {
      console.error("shortcut probe failed:", e);
      statusEl.textContent = `Probe failed: ${e.message}`;
      statusEl.dataset.state = "error";
    } finally {
      testBtn.disabled = false;
    }
  });

  return {
    showStatus(text, state) {
      const el = ensureProbePanel();
      el.textContent = text;
      el.dataset.state = state || "";
    },
  };
}

async function loadShortcutIdentity(form, actions, svc, probe) {
  if (!svc.configured || !probe) return;
  const usernameField = form.querySelector('[data-key="username"]');
  try {
    const body = await api.get("/api/integrations/shortcut/me").catch(() => null);
    if (!body) return; 
    const mention = body?.data?.mention_name;
    if (!mention) return;
    const name = body.data.name ? ` — ${body.data.name}` : "";
    probe.showStatus(`Connected as @${mention}${name}.`, "ok");
    if (usernameField && !usernameField.value) {
      usernameField.value = mention;
      usernameField.dispatchEvent(new Event("input", { bubbles: true }));
    }
  } catch (e) {
    console.error("shortcut identity load failed:", e);
  }
}

function attachGithubTestButton(form, actions) {
  const tokenField = form.querySelector('[data-key="personal_access_token"]');
  const usernameField = form.querySelector('[data-key="username"]');
  if (!tokenField || !usernameField || !actions) return;

  const cancelBtn = actions.querySelector('[data-action="cancel"]');
  const testBtn = document.createElement("button");
  testBtn.type = "button";
  testBtn.className = "ghost";
  testBtn.textContent = "Test connection";
  markInjected(testBtn);
  if (cancelBtn) {
    actions.insertBefore(testBtn, cancelBtn);
  } else {
    actions.appendChild(testBtn);
  }

  let probePanel = null;
  let status = null;
  const ensureProbePanel = () => {
    if (probePanel) return status;
    probePanel = document.createElement("div");
    probePanel.className = "chat-integration-probe-panel";
    markInjected(probePanel);
    probePanel.setAttribute("role", "group");
    probePanel.setAttribute("aria-label", "Test connection status");
    status = document.createElement("p");
    status.className = "chat-integration-discover-status";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    probePanel.appendChild(status);
    actions.parentNode.insertBefore(probePanel, actions);
    return status;
  };

  testBtn.addEventListener("click", async () => {
    testBtn.disabled = true;
    const statusEl = ensureProbePanel();
    statusEl.textContent = "Testing GitHub connection…";
    statusEl.dataset.state = "pending";
    const token = tokenField.value.trim();
    if (!token) {
      testBtn.disabled = false;
      statusEl.textContent = "Please fill in the personal access token first.";
      statusEl.dataset.state = "error";
      return;
    }
    try {
      const body = await probeGithub(token);
      statusEl.dataset.state = "ok";
      const name = body.name ? ` — ${body.name}` : "";
      const plan = body.plan ? ` (${body.plan} plan)` : "";
      statusEl.textContent = `Connected as @${body.login}${name}${plan}.`;
      if (!usernameField.value) {
        usernameField.value = body.login;
        usernameField.dispatchEvent(new Event("input", { bubbles: true }));
      }
    } catch (e) {
      console.error("github probe failed:", e);
      statusEl.textContent = `Probe failed: ${e.message}`;
      statusEl.dataset.state = "error";
    } finally {
      testBtn.disabled = false;
    }
  });
}

async function openIntegrationEditor(svc) {
  const handle = await openEditor(svc, { loading: true });
  if (!handle) return;
  let fresh = svc;
  try {
    const fetched = await fetchIntegration(svc.id);
    if (fetched) fresh = fetched;
  } catch (e) {
    console.error(`failed to refetch integration ${svc.id}:`, e);
  }
  handle.prefill(fresh);
  handle.setLoading(false);

  const first = handle.form.querySelector("input, select, textarea");
  if (first && handle.isOpen()) first.focus();
}

let currentSvcId = null;
let editorLoading = false;
let closeCurrentEditor = null;

function initialFieldValues(svc, managed) {
  const values = {};
  for (const f of svc.fields || []) {
    if (managed.has(f.key)) continue;
    if (f.kind === "checkbox") values[f.key] = f.value === "true" ? "true" : "false";
    else values[f.key] = typeof f.value === "string" ? f.value : "";
  }
  return values;
}

function markInjected(el) {
  el.dataset.injected = "service";
}

function purgeServiceInjections(form) {
  if (!form) return;
  for (const el of form.querySelectorAll('[data-injected="service"]')) el.remove();
}

async function openEditor(svc, opts = {}) {
  const previouslyFocused = document.activeElement;
  const overlay = document.createElement("div");
  overlay.className = "drawer";
  overlay.hidden = true;
  overlay.dataset.open = "false";

  const scrim = document.createElement("button");
  scrim.type = "button";
  scrim.className = "drawer__scrim";
  scrim.tabIndex = -1;
  scrim.setAttribute("aria-label", "Close");
  scrim.addEventListener("click", () => close());

  const drawer = document.createElement("aside");
  drawer.className = "drawer__panel";
  drawer.setAttribute("role", "dialog");
  drawer.setAttribute("aria-modal", "true");
  drawer.setAttribute("aria-label", `Configure ${svc.display_name}`);

  const host = document.getElementById("integration-editor-host");
  const hook = integrationEditor;
  if (!host || !hook) return null;

  let closed = false;
  let loading = !!opts.loading;
  const finishClose = () => {
    document.body.appendChild(host);
    host.hidden = true;
    if (previouslyFocused && typeof previouslyFocused.focus === "function") {
      previouslyFocused.focus();
    }
  };
  const close = () => {
    if (closed) return;
    closed = true;
    closeCurrentEditor = null;
    document.removeEventListener("keydown", onKeydown, true);
    closeDrawerRoot(overlay, { remove: true, onClosed: finishClose });
  };
  const onKeydown = (e) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  };
  closeCurrentEditor = close;

  drawer.appendChild(host);
  host.hidden = false;
  overlay.appendChild(scrim);
  overlay.appendChild(drawer);
  document.body.appendChild(overlay);
  document.addEventListener("keydown", onKeydown, true);
  openDrawerRoot(overlay);

  currentSvcId = svc.id;
  editorLoading = loading;
  const managed = new Set(svc.managed_fields || []);
  await hook.open({
    title: `Configure ${svc.display_name}`,
    subtitle: MODAL_SUBTITLES[svc.id] ||
      "Credentials are encrypted with AES-256-GCM at rest. The chat agents use them when you ask the assistant to read or act on this service.",
    docsUrl: svc.docs_url || "",
    configured: !!svc.configured,
    submitLabel: svc.configured ? "Save changes" : "Save",
    loading,
    fields: (svc.fields || []).filter((f) => !managed.has(f.key)),
    values: initialFieldValues(svc, managed),
  });

  const form = hook.getForm();
  const actions = form ? form.querySelector(".chat-integration-actions") : null;
  purgeServiceInjections(form);

  if (svc.id === CALDAV_SERVICE_ID) {
    attachCalDavDiscover(form, drawer);
  }
  if (svc.id === "email_imap" || svc.id === "email_smtp") {
    attachEmailPortAutofill(form, svc.id);
    attachEmailTestButton(form, drawer, actions, svc.id);
  }
  if (svc.id === GITHUB_SERVICE_ID) {
    attachGithubTestButton(form, actions);
    attachGithubReposPickerButton(form);
    attachGithubAccountsSection(form, actions, svc);
  }
  if (svc.id === METRICS_SERVICE_ID) {
    attachMetricsEndpointsSection(form, actions, svc);
  }
  if (svc.id === SHORTCUT_SERVICE_ID) {
    const probe = attachShortcutTestButton(form, actions);
    loadShortcutIdentity(form, actions, svc, probe);
    attachShortcutGroupSelect(form);
    attachShortcutWorkflowSelect(form);
    attachShortcutWorkflowStateSelect(form);
    attachShortcutTemplatesEditor(form);
    attachShortcutOauthButtons(form, actions, svc);
  }

  if (!loading && form) {
    const firstControl = form.querySelector("input, select, textarea");
    if (firstControl) firstControl.focus();
  }

  const setLoading = (v) => {
    loading = v;
    editorLoading = v;
    hook.setLoading(v);
  };
  const prefill = (freshSvc) => {
    if (closed) return;
    hook.prefill(freshSvc);
  };
  return {
    form,
    prefill,
    setLoading,
    isOpen: () => !closed && overlay.isConnected,
  };
}

{
  document.addEventListener("nagent:integration-submit", async (e) => {
    const form = e.detail?.form;
    if (!form || !currentSvcId) return;
    if (editorLoading) return;
    const fields = {};
    for (const ctrl of form.querySelectorAll("input, select, textarea")) {
      if (ctrl.type === "checkbox") {
        fields[ctrl.dataset.key] = ctrl.checked ? "true" : "false";
        continue;
      }
      if (!ctrl.value) continue;
      fields[ctrl.dataset.key] = ctrl.value;
    }
    try {
      await putCredentials(currentSvcId, fields);
      closeCurrentEditor?.();
      await renderList();
      document.dispatchEvent(
        new CustomEvent("integrationsupdated", { detail: { service: currentSvcId } }),
      );
    } catch (err) {
      console.error("save credentials failed:", err);
      alert(`Save failed: ${err.message}`);
    }
  });
  document.addEventListener("nagent:integration-close", () => {
    closeCurrentEditor?.();
  });
  document.addEventListener("nagent:integration-remove", async () => {
    if (!currentSvcId) return;
    try {
      await deleteCredentials(currentSvcId);
      closeCurrentEditor?.();
      await renderList();
      document.dispatchEvent(
        new CustomEvent("integrationsupdated", { detail: { service: currentSvcId } }),
      );
    } catch (e) {
      console.error("delete credentials failed:", e);
      alert(`Delete failed: ${e.message}`);
    }
  });
}

async function putCredentials(serviceId, fields) {
  await api.put(`/api/integrations/${encodeURIComponent(serviceId)}/credentials`, { fields });
}

async function deleteCredentials(serviceId) {
  await api.del(`/api/integrations/${encodeURIComponent(serviceId)}/credentials`);
}

function bindOpenRefresh() {
  document.addEventListener("draweropen", (e) => {
    if (e?.detail?.name !== "env") return;
    renderList();
  });
}

function refreshOnAuthChange() {
  let attempts = 0;
  const tick = () => {
    attempts += 1;
    const visible = !document.getElementById(SECTION_ID)?.hidden;
    if (isAuthed() && !visible) {
      renderList();
    } else if (!isAuthed() && visible) {
      setSectionVisible(false);
    }
    if (attempts < 30) setTimeout(tick, 1000);
  };
  tick();
}

bindOpenRefresh();
refreshOnAuthChange();
showShortcutOauthResultBanner();

export const integrations = {
  openEditor: openIntegrationEditor,
  renderList,
};
