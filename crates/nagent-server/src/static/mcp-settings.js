// MCP servers settings tab (plan 1796030114001).
//
// Per-user remote MCP servers registered through `/v1/mcp/servers`.
// The section lives inside `#app-shell-template`, which `auth.js`
// clones into `#app-root` only after the `/api/me` probe — so a
// top-level `getElementById(...).addEventListener(...)` would bind to
// nothing (the template content is inert) and the add-form would fall
// back to a native GET submit (page reload, nothing saved). All
// handlers here are therefore delegated at `document` level, which
// survives the clone and any later re-clone after logout/login.

const MCP_LIST_ID = "settings-mcp-servers-list";
const MCP_FORM_ID = "mcp-server-add-form";

function csrfHeaders() {
  return window.nagentAuth?.csrfHeaders?.() || undefined;
}

function isAuthed() {
  return !!window.nagentAuth?.getUser?.();
}

/** Derive a slug name from an MCP endpoint URL host, e.g.
 *  `https://mcp.shortcut.com/mcp` → `shortcut`. Returns "" when the
 *  URL cannot be parsed (the form's own validation reports it). */
function nameFromUrl(rawUrl) {
  try {
    const host = new URL(rawUrl).hostname.toLowerCase();
    // `mcp.shortcut.com` → `shortcut`; `api.example.com` → `api`.
    const label = host.replace(/^(mcp|www)\./, "").split(".")[0];
    return label
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 41);
  } catch (_e) {
    return "";
  }
}

/** One tool entry as a readable label. The probe route returns
 *  `{ name, description, read_only, destructive, open_world }`
 *  objects while the create/update routes return bare agent-name
 *  strings — handle both so `join()` never stringifies an object
 *  into `[object Object]`. */
function toolLabel(t) {
  if (typeof t === "string") return t;
  if (!t || typeof t !== "object") return String(t);
  const flags = [];
  if (t.destructive) flags.push("destructive");
  if (t.open_world) flags.push("open-world");
  if (t.read_only && !t.destructive && !t.open_world) flags.push("read-only");
  const name = t.name || "(unnamed tool)";
  return flags.length ? `${name} (${flags.join(", ")})` : name;
}

function formatTools(tools) {
  return tools.map(toolLabel).join(", ");
}

async function fetchMcpServers() {
  const resp = await fetch("/v1/mcp/servers", { credentials: "same-origin" });
  if (resp.status === 404) return null; // mcp-agent feature off
  if (resp.status === 401) return null; // not signed in
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  const body = await resp.json();
  return body.data || [];
}

function renderMcpServerRow(srv, knownTools) {
  const li = document.createElement("li");
  li.className = "mcp-server-row";
  li.dataset.mcpName = srv.name;

  const header = document.createElement("div");
  header.className = "mcp-server-row-header";
  const title = document.createElement("strong");
  title.textContent = `mcp_${srv.name}`;
  const url = document.createElement("span");
  url.className = "mcp-server-row-url";
  url.textContent = srv.url;
  const badge = document.createElement("span");
  badge.className = "mcp-server-badge";
  badge.textContent = srv.enabled ? "enabled" : "disabled";
  header.append(title, url, badge);

  const actions = document.createElement("div");
  actions.className = "mcp-server-row-actions";
  const toggleBtn = document.createElement("button");
  toggleBtn.type = "button";
  toggleBtn.className = "ghost";
  toggleBtn.dataset.mcpAction = "toggle";
  toggleBtn.dataset.mcpName = srv.name;
  // A disabled server contributes zero agents: its tools stay out of
  // the chat / LLM tool surface until the user enables it.
  toggleBtn.textContent = srv.enabled ? "Disable" : "Enable";
  actions.append(toggleBtn);
  const probeBtn = document.createElement("button");
  probeBtn.type = "button";
  probeBtn.className = "ghost";
  probeBtn.dataset.mcpAction = "probe";
  probeBtn.dataset.mcpName = srv.name;
  probeBtn.textContent = "List tools";
  actions.append(probeBtn);
  if (srv.auth === "oauth") {
    const reconnectBtn = document.createElement("button");
    reconnectBtn.type = "button";
    reconnectBtn.className = "ghost";
    reconnectBtn.dataset.mcpAction = "connect";
    reconnectBtn.dataset.mcpName = srv.name;
    reconnectBtn.textContent = srv.has_token ? "Reconnect OAuth" : "Connect OAuth";
    actions.append(reconnectBtn);
  }
  const delBtn = document.createElement("button");
  delBtn.type = "button";
  delBtn.className = "ghost danger";
  delBtn.dataset.mcpAction = "delete";
  delBtn.dataset.mcpName = srv.name;
  delBtn.textContent = "Remove";
  actions.append(delBtn);

  const out = document.createElement("div");
  out.className = "mcp-server-probe-result";
  if (knownTools && knownTools.length) {
    out.textContent = "Tools: " + formatTools(knownTools);
  } else {
    out.textContent = srv.has_token ? "Bearer token saved." : "No token saved.";
  }

  li.append(header, actions, out);
  return li;
}

// Tools discovered at create time, keyed by server name — survives a
// re-render until the next page load (the GET list does not carry
// them; the probe button re-fetches on demand).
const toolsByServer = new Map();
// Latest GET /v1/mcp/servers rows, keyed by name — the Enable/Disable
// toggle PUTs the full row back with `enabled` flipped.
const serversByName = new Map();

async function renderMcpServers() {
  const root = document.getElementById(MCP_LIST_ID);
  if (!root) return;
  root.replaceChildren();
  if (!isAuthed()) return;
  let servers;
  try {
    servers = await fetchMcpServers();
  } catch (e) {
    console.warn("mcp servers list failed:", e);
    return;
  }
  if (servers === null) {
    const li = document.createElement("li");
    li.className = "chat-integrations-empty";
    li.textContent = "MCP remote agents are not enabled on this server.";
    root.appendChild(li);
    return;
  }
  if (!servers.length) {
    const li = document.createElement("li");
    li.className = "chat-integrations-empty";
    li.textContent = "No MCP servers yet — paste an endpoint URL above.";
    root.appendChild(li);
    return;
  }
  for (const srv of servers) {
    serversByName.set(srv.name, srv);
    root.appendChild(renderMcpServerRow(srv, toolsByServer.get(srv.name)));
  }
}

/** Flip `enabled` on one server. The PUT replaces the row, so the
 *  full stored shape is sent back (token omitted = kept in vault).
 *  Enabling runs discovery server-side and returns the registered
 *  `tools`; disabling unregisters every `mcp_<name>_*` agent. */
async function toggleMcpServer(name) {
  const srv = serversByName.get(name);
  if (!srv) return;
  const resp = await fetch(`/v1/mcp/servers/${encodeURIComponent(name)}`, {
    method: "PUT",
    credentials: "same-origin",
    headers: { "content-type": "application/json", ...(csrfHeaders() || {}) },
    body: JSON.stringify({
      name: srv.name,
      url: srv.url,
      auth: srv.auth,
      enabled: !srv.enabled,
      tool_allowlist: srv.tool_allowlist || [],
    }),
  });
  const body = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    window.alert(`Toggle failed: ${body?.error || `HTTP ${resp.status}`}`);
    return;
  }
  if (body.enabled === false) toolsByServer.delete(name);
  else if (Array.isArray(body.tools) && body.tools.length) toolsByServer.set(name, body.tools);
  renderMcpServers();
}

async function probeMcpServer(name, out) {
  if (out) out.textContent = "Probing…";
  try {
    const resp = await fetch(`/v1/mcp/servers/${encodeURIComponent(name)}/probe`, {
      method: "POST",
      credentials: "same-origin",
      headers: { "content-type": "application/json", ...(csrfHeaders() || {}) },
      body: "{}",
    });
    const body = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(body?.error || `HTTP ${resp.status}`);
    const tools = Array.isArray(body.tools) ? body.tools : [];
    toolsByServer.set(name, tools);
    if (out) {
      out.textContent = tools.length
        ? "Tools: " + formatTools(tools)
        : "Server reachable, but it exposed no tools.";
    }
  } catch (e) {
    if (out) out.textContent = `Probe failed: ${e.message}`;
  }
}

async function deleteMcpServer(name) {
  if (!window.confirm(`Remove MCP server "${name}" and its saved token?`)) return;
  const resp = await fetch(`/v1/mcp/servers/${encodeURIComponent(name)}`, {
    method: "DELETE",
    credentials: "same-origin",
    headers: { ...(csrfHeaders() || {}) },
  });
  if (!resp.ok && resp.status !== 404) {
    window.alert(`Remove failed: HTTP ${resp.status}`);
    return;
  }
  toolsByServer.delete(name);
  renderMcpServers();
}

function setFormStatus(form, msg, isError) {
  const status = form.querySelector(".mcp-server-form-status");
  if (status) {
    status.textContent = msg;
    status.classList.toggle("mcp-form-error", !!isError);
  }
}

function revealTokenField(form) {
  const authSelect = form.querySelector('select[name="auth"]');
  const tokenField = form.querySelector("[data-mcp-token-field]");
  const tokenInput = form.querySelector('input[name="token"]');
  if (authSelect) authSelect.value = "bearer";
  if (tokenField) tokenField.hidden = false;
  if (tokenInput) tokenInput.required = true;
}

async function handleAddSubmit(form) {
  const fd = new FormData(form);
  const url = String(fd.get("url") || "").trim();
  let name = String(fd.get("name") || "").trim();
  if (!name) name = nameFromUrl(url);
  const allowlist = String(fd.get("tool_allowlist") || "")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  const payload = {
    name,
    url,
    auth: String(fd.get("auth") || "none"),
    tool_allowlist: allowlist,
    enabled: fd.get("enabled") === "on",
  };
  const token = String(fd.get("token") || "").trim();
  if (payload.auth === "bearer" && token) payload.token = token;
  if (!name) {
    setFormStatus(form, "Could not derive a name from that URL — set one explicitly.", true);
    return;
  }
  setFormStatus(form, "Adding…");
  const btn = form.querySelector("#mcp-server-add-btn");
  if (btn) btn.disabled = true;
  try {
    const resp = await fetch("/v1/mcp/servers", {
      method: "POST",
      credentials: "same-origin",
      headers: { "content-type": "application/json", ...(csrfHeaders() || {}) },
      body: JSON.stringify(payload),
    });
    const body = await resp.json().catch(() => ({}));
    if (!resp.ok) throw new Error(body?.error || `HTTP ${resp.status}`);
    const tools = Array.isArray(body.tools) ? body.tools : [];
    if (tools.length) toolsByServer.set(name, tools);
    if (payload.auth === "oauth" && body.oauth_start_url) {
      // Seamless flow: the row is saved, now send the browser through
      // the OAuth dance (discovery + DCR + PKCE happen server-side at
      // /start). The callback redirects back to /?mcp_connected=…
      setFormStatus(form, "Redirecting to the server's OAuth login…");
      window.location.href = body.oauth_start_url;
      return;
    }
    if (body.discovery_error) {
      const msg = String(body.discovery_error);
      if (/401|403|unauthorized|forbidden|auth required/i.test(msg)) {
        // The endpoint wants auth: offer the two supported ways —
        // OAuth (browser redirect) or a pasted bearer token.
        const authSelect = form.querySelector('select[name="auth"]');
        if (authSelect && authSelect.value !== "oauth") authSelect.value = "oauth";
        setFormStatus(
          form,
          `Saved as "${name}", but the server requires authentication — pick "OAuth (connect in browser)" and Add again, or paste a bearer token under Advanced.`,
          true,
        );
      } else {
        setFormStatus(
          form,
          `Saved as "${name}", but tool discovery failed: ${msg}`,
          true,
        );
      }
    } else {
      setFormStatus(
        form,
        tools.length
          ? `Added — ${tools.length} tool(s) now available in chat.`
          : body.enabled === false
            ? `Added "${name}" — disabled: its tools stay hidden from chat until you press Enable on its row.`
            : `Added "${name}" (server exposed no tools yet).`,
      );
      form.reset();
      const tokenField = form.querySelector("[data-mcp-token-field]");
      const tokenInput = form.querySelector('input[name="token"]');
      const authSelect = form.querySelector('select[name="auth"]');
      if (authSelect) authSelect.value = "none";
      if (tokenField) tokenField.hidden = true;
      if (tokenInput) tokenInput.required = false;
    }
    renderMcpServers();
  } catch (e) {
    setFormStatus(form, `Save failed: ${e.message}`, true);
  } finally {
    if (btn) btn.disabled = false;
  }
}

// ---- Document-level delegation (survives #app-shell-template
// cloning and re-cloning after logout/login) ----------------------------

document.addEventListener("submit", (ev) => {
  const form = ev.target;
  if (!(form instanceof HTMLFormElement) || form.id !== MCP_FORM_ID) return;
  ev.preventDefault();
  handleAddSubmit(form);
});

document.addEventListener("change", (ev) => {
  const el = ev.target;
  if (!(el instanceof HTMLSelectElement)) return;
  if (el.name !== "auth") return;
  const form = el.closest("form");
  if (!form || form.id !== MCP_FORM_ID) return;
  const bearer = el.value === "bearer";
  const tokenField = form.querySelector("[data-mcp-token-field]");
  const tokenInput = form.querySelector('input[name="token"]');
  if (tokenField) tokenField.hidden = !bearer;
  if (tokenInput) tokenInput.required = bearer;
});

document.addEventListener("click", (ev) => {
  const btn = ev.target instanceof Element ? ev.target.closest("[data-mcp-action]") : null;
  if (!btn) return;
  const action = btn.dataset.mcpAction;
  const name = btn.dataset.mcpName || "";
  const out = btn.closest("li")?.querySelector(".mcp-server-probe-result") || null;
  if (action === "probe") probeMcpServer(name, out);
  else if (action === "toggle") toggleMcpServer(name);
  else if (action === "delete") deleteMcpServer(name);
  else if (action === "connect") {
    window.location.href = `/api/auth/mcp/${encodeURIComponent(name)}/start`;
  }
});

// OAuth callback redirects to `/?mcp_connected=<name>` (or
// `?mcp_error=…`) — surface it as a banner on the MCP tab and strip
// the params from the URL (same pattern as the shortcut OAuth banner).
function showOAuthResultBanner() {
  const params = new URLSearchParams(location.search);
  const connected = params.get("mcp_connected");
  const error = params.get("mcp_error");
  if (!connected && !error) return;
  params.delete("mcp_connected");
  params.delete("mcp_error");
  const qs = params.toString();
  history.replaceState(null, "", location.pathname + (qs ? `?${qs}` : ""));
  const anchor = document.getElementById(MCP_LIST_ID);
  if (!anchor || !anchor.parentElement) return;
  const banner = document.createElement("li");
  banner.className = "settings-integrations-banner";
  banner.textContent = connected
    ? `MCP server "mcp_${connected}" connected via OAuth — its tools are now available in chat.`
    : `MCP OAuth connection failed (${error || "unknown error"}).`;
  anchor.parentElement.insertBefore(banner, anchor);
}

// Initial render once the app shell is in the DOM (and on every
// re-mount after login).
window.addEventListener("app-shell-mounted", () => {
  showOAuthResultBanner();
  renderMcpServers();
});
if (document.getElementById(MCP_LIST_ID)) {
  showOAuthResultBanner();
  renderMcpServers();
}
