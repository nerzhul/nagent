import { reactive, ref } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { mountApp, useApi, isAuthenticated } from "/static/vue-support.js";

function nameFromUrl(rawUrl) {
  try {
    const host = new URL(rawUrl).hostname.toLowerCase();
    const label = host.replace(/^(mcp|www)\./, "").split(".")[0];
    return label
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 41);
  } catch (_e) {
    return "";
  }
}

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

function readBanner() {
  const params = new URLSearchParams(location.search);
  const connected = params.get("mcp_connected");
  const error = params.get("mcp_error");
  if (!connected && !error) return "";
  params.delete("mcp_connected");
  params.delete("mcp_error");
  const qs = params.toString();
  history.replaceState(null, "", location.pathname + (qs ? `?${qs}` : ""));
  if (connected) {
    return `MCP server "mcp_${connected}" connected via OAuth — its tools are now available in chat.`;
  }
  return `MCP OAuth connection failed (${error || "unknown error"}).`;
}

const McpSettings = {
  setup() {
    const api = useApi();
    const authed = ref(isAuthenticated());
    const servers = ref([]);
    const toolsByServer = reactive({});
    const probing = ref("");
    const banner = ref("");
    const status = ref("");
    const statusError = ref(false);
    const busy = ref(false);
    const form = reactive({
      url: "",
      name: "",
      auth: "none",
      token: "",
      allowlist: "",
      enabled: true,
    });

    async function load() {
      authed.value = isAuthenticated();
      if (!authed.value) {
        servers.value = [];
        return;
      }
      try {
        const resp = await fetch("/v1/mcp/servers", { credentials: "same-origin" });
        if (resp.status === 404 || resp.status === 401) {
          servers.value = null;
          return;
        }
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const body = await resp.json();
        servers.value = body.data || [];
      } catch (e) {
        console.warn("mcp servers list failed:", e);
      }
    }

    function rowToolsText(srv) {
      if (probing.value === srv.name) return "Probing…";
      const tools = toolsByServer[srv.name];
      if (tools && tools.length) return "Tools: " + formatTools(tools);
      return srv.has_token ? "Bearer token saved." : "No token saved.";
    }

    async function toggle(name) {
      const srv = servers.value.find((s) => s.name === name);
      if (!srv) return;
      try {
        const body = await api.put(`/v1/mcp/servers/${encodeURIComponent(name)}`, {
          name: srv.name,
          url: srv.url,
          auth: srv.auth,
          enabled: !srv.enabled,
          tool_allowlist: srv.tool_allowlist || [],
        });
        if (body.enabled === false) delete toolsByServer[name];
        else if (Array.isArray(body.tools) && body.tools.length) toolsByServer[name] = body.tools;
      } catch (e) {
        window.alert(`Toggle failed: ${e.data?.error || e.message}`);
        return;
      }
      await load();
    }

    async function probe(name) {
      probing.value = name;
      try {
        const body = await api.post(`/v1/mcp/servers/${encodeURIComponent(name)}/probe`, {});
        const tools = Array.isArray(body.tools) ? body.tools : [];
        toolsByServer[name] = tools;
      } catch (e) {
        toolsByServer[name] = [];
        window.alert(`Probe failed: ${e.data?.error || e.message}`);
      } finally {
        probing.value = "";
      }
    }

    async function remove(name) {
      if (!(await window.nagentConfirm(`Remove MCP server "${name}" and its saved token?`, { confirmLabel: "Remove" }))) return;
      try {
        await api.del(`/v1/mcp/servers/${encodeURIComponent(name)}`);
      } catch (e) {
        if (e.status !== 404) {
          window.alert(`Remove failed: ${e.data?.error || e.message}`);
          return;
        }
      }
      delete toolsByServer[name];
      await load();
    }

    function connect(name) {
      window.location.href = `/api/auth/mcp/${encodeURIComponent(name)}/start`;
    }

    function setStatus(msg, isErr = false) {
      status.value = msg;
      statusError.value = !!isErr;
    }

    function resetForm() {
      form.url = "";
      form.name = "";
      form.auth = "none";
      form.token = "";
      form.allowlist = "";
      form.enabled = true;
    }

    async function onSubmit() {
      const url = form.url.trim();
      let name = form.name.trim() || nameFromUrl(url);
      const allowlist = form.allowlist
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const payload = {
        name,
        url,
        auth: form.auth,
        tool_allowlist: allowlist,
        enabled: form.enabled,
      };
      const token = form.token.trim();
      if (payload.auth === "bearer" && token) payload.token = token;
      if (!name) {
        setStatus("Could not derive a name from that URL — set one explicitly.", true);
        return;
      }
      setStatus("Adding…");
      busy.value = true;
      try {
        const body = await api.post("/v1/mcp/servers", payload);
        const tools = Array.isArray(body.tools) ? body.tools : [];
        if (tools.length) toolsByServer[name] = tools;
        if (payload.auth === "oauth" && body.oauth_start_url) {
          setStatus("Redirecting to the server's OAuth login…");
          window.location.href = body.oauth_start_url;
          return;
        }
        if (body.discovery_error) {
          const msg = String(body.discovery_error);
          if (/401|403|unauthorized|forbidden|auth required/i.test(msg)) {
            if (form.auth !== "oauth") form.auth = "oauth";
            setStatus(
              `Saved as "${name}", but the server requires authentication — pick "OAuth (connect in browser)" and Add again, or paste a bearer token under Advanced.`,
              true,
            );
          } else {
            setStatus(`Saved as "${name}", but tool discovery failed: ${msg}`, true);
          }
        } else {
          setStatus(
            tools.length
              ? `Added — ${tools.length} tool(s) now available in chat.`
              : body.enabled === false
                ? `Added "${name}" — disabled: its tools stay hidden from chat until you press Enable on its row.`
                : `Added "${name}" (server exposed no tools yet).`,
          );
          resetForm();
        }
        await load();
      } catch (e) {
        setStatus(`Save failed: ${e.data?.error || e.message}`, true);
      } finally {
        busy.value = false;
      }
    }

    function boot() {
      banner.value = readBanner();
      load();
    }

    boot();
    return {
      authed, servers, banner, status, statusError, busy, form,
      rowToolsText, toggle, probe, remove, connect, onSubmit,
    };
  },
};

function mountMcpSettings() {
  mountApp("#settings-mcp", McpSettings);
}

window.addEventListener("app-shell-mounted", mountMcpSettings);
mountMcpSettings();
