// nagent — GitHub "PRs" dashboard tab.
//
// Shows the top-menu "PRs" tab only when the GitHub integration has
// the "Show my PRs dashboard" checkbox ticked (GET
// /api/integrations/github → field `show_dashboard`). The PR table
// comes from the pure-API endpoint
//   GET /api/integrations/github/prs?repo=&state=open&limit=
// which reads the caller's vault token and the configured
// `dashboard_repos` list server-side — the LLM is never involved in
// this view.
//
// The "CI status" and "Stories" checkboxes do NOT reload the list:
// each row is enriched progressively through the per-PR endpoints
//   GET /api/integrations/github/prs/:owner/:repo/:number/ci
//   GET /api/integrations/github/prs/:owner/:repo/:number/shortcut
// (a small concurrency pool, each row's badge updates as its answer
// arrives) so the table stays visible while the statuses stream in.
// The Story column shows the Shortcut stories linked to the PR —
// detected from the title (`sc-123`), the branch name, and the
// Shortcut app's comments, then verified against the story itself
// when the Shortcut integration is configured.
//
// Classic deferred script (like mode.js / shortcut-stories.js): the
// mode toggle is exposed as `window.__nagentMode`.

(function () {
  "use strict";

  const LIST_PATH = "/api/integrations/github/prs";
  const INTEGRATION_PATH = "/api/integrations/github";
  // Plan 1795793328177: the named GitHub accounts behind the
  // cross-account `?account=` filter dropdown.
  const ACCOUNTS_PATH = "/api/integrations/github/accounts";

  const els = {
    tbody: document.getElementById("prs-list"),
    status: document.getElementById("prs-status"),
    account: document.getElementById("prs-account-filter"),
    filter: document.getElementById("prs-repo-filter"),
    state: document.getElementById("prs-state"),
    enrich: document.getElementById("prs-enrich"),
    enrichStories: document.getElementById("prs-enrich-stories"),
    drafts: document.getElementById("prs-include-drafts"),
    refresh: document.getElementById("prs-refresh"),
    manageRepos: document.getElementById("prs-manage-repos"),
    table: document.getElementById("prs-table"),
  };

  // True when the tab is visible; drives whether we fetch at all.
  let tabVisible = false;
  // The filters the currently-rendered table was loaded with, so the
  // Refresh button re-runs the same query.
  let currentRepo = "";
  let currentState = "open";
  // `?account=` filter: "all" (cross-account aggregation, the
  // server default) or one named account.
  let currentAccount = "all";
  // Whether to enrich rows with CI status / Shortcut story links.
  // Opt-in checkboxes; when on, each row is fetched progressively via
  // the per-PR endpoints and its badge updates in place — the list is
  // never hidden behind a loader for this.
  let enrichCi = false;
  let enrichStories = false;
  let includeDrafts = false;
  // The rows of the last successful load, so header clicks can
  // re-sort client-side without refetching.
  let lastRows = [];
  // Current client-side sort: { key, dir } — null means "server
  // order" (updated_at desc).
  let sortSpec = null;
  // Generation counter: bumped on every re-render / toggle so stale
  // in-flight enrichment answers are discarded.
  let enrichGen = 0;
  // Base status line + per-kind progress notes ("CI 3/12"), composed
  // by renderStatusLine.
  let baseStatus = { message: "", state: "" };
  const progressNotes = {};

  function setStatus(message, state) {
    baseStatus = { message: message || "", state: state || "" };
    renderStatusLine();
  }

  function renderStatusLine() {
    if (!els.status) return;
    const notes = Object.values(progressNotes).join(" · ");
    els.status.textContent = notes
      ? `${baseStatus.message} · ${notes}`
      : baseStatus.message;
    els.status.dataset.state = notes ? "pending" : baseStatus.state;
  }

  // Network guard for every dashboard call: a 20 s timeout plus an
  // optional caller AbortSignal (superseded loads are cancelled), so
  // a hung upstream can never wedge the view.
  const FETCH_TIMEOUT_MS = 20_000;

  // Fetch mechanics come from the shared window.nagentApi (vue-support.js);
  // only the 20 s timeout + caller-signal plumbing stays local.
  async function apiFetch(path, signal) {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), FETCH_TIMEOUT_MS);
    const onAbort = () => ctrl.abort();
    if (signal) {
      if (signal.aborted) ctrl.abort();
      else signal.addEventListener("abort", onAbort, { once: true });
    }
    try {
      return await window.nagentApi.get(path, { signal: ctrl.signal });
    } finally {
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onAbort);
    }
  }

  // --- Tab visibility -----------------------------------------------------

  async function dashboardEnabled() {
    try {
      const svc = await apiFetch(INTEGRATION_PATH);
      if (!svc || svc.configured !== true) return false;
      const field = (svc.fields || []).find((f) => f.key === "show_dashboard");
      return !!field && field.value === "true";
    } catch (e) {
      // Not logged in / server without the github-agent feature:
      // the tab simply stays hidden.
      return false;
    }
  }

  async function refreshTabVisibility() {
    const on = await dashboardEnabled();
    tabVisible = on;
    if (window.__nagentMode?.setPrsEnabled) {
      window.__nagentMode.setPrsEnabled(on);
    }
    if (on) prefetchStoriesPromptInputs();
  }

  // --- Rendering ----------------------------------------------------------

  // Shared date + https-URL guards live in window.nagentUi (vue-support.js).
  const safeHttpsUrl = (url) => window.nagentUi.safeHttpsUrl(url);

  function rowKey(pr) {
    return `${pr.repo || ""}#${pr.number ?? ""}`;
  }

  function showChatMode() {
    const btn = document.getElementById("mode-discussion-btn");
    if (btn) btn.click();
  }

  function sendPromptToChat(prompt) {
    const chat = window.__nagentChat;
    if (chat && typeof chat.sendNew === "function") {
      chat.sendNew(prompt);
    } else if (chat && typeof chat.send === "function") {
      chat.send(prompt);
    } else {
      setStatus("Chat is not available in this view.", "error");
    }
  }

  function openInChat(prompt) {
    showChatMode();
    sendPromptToChat(prompt);
  }

  let storiesPromptPending = false;

  async function openStoriesPrompt(pr, btn) {
    if (storiesPromptPending) return;
    storiesPromptPending = true;
    const label = btn ? btn.textContent : "";
    if (btn) {
      btn.disabled = true;
      btn.setAttribute("aria-busy", "true");
      btn.textContent = "Preparing…";
    }
    showChatMode();
    try {
      sendPromptToChat(await storiesPromptFor(pr));
    } finally {
      storiesPromptPending = false;
      if (btn) {
        btn.disabled = false;
        btn.removeAttribute("aria-busy");
        btn.textContent = label;
      }
    }
  }

  function prRef(pr) {
    return `${pr.repo || ""}#${pr.number ?? ""}`;
  }

  function analyzePromptFor(pr) {
    const title = (pr.title || "").replace(/"/g, "\\\"");
    return `Analyse the GitHub PR \`${prRef(pr)}\` titled "${title}". `
      + `Use \`github_get_pr\` for the metadata and body`
      + `${pr.account ? ` with \`account\`="${pr.account}"` : ""}. `
      + `Produce: 1) summary of intent, 2) risk areas, 3) missing tests / docs, `
      + `4) suggested review comments, 5) follow-up tasks. `
      + `Answer in the user's chat language.`;
  }

  // Registered agent names, fetched once from /v1/agents. The native
  // `shortcut_*` agents are an opt-in cargo feature (off by default),
  // so in a default build the Shortcut tools only exist as
  // `mcp_shortcut_*` from the user's MCP server; hardcoding the
  // native names made the LLM call an unregistered name ("unknown
  // agent"). shortcutToolName resolves whichever variant is live.
  let agentNamesPromise = null;
  function fetchAgentNames() {
    if (!agentNamesPromise) {
      agentNamesPromise = fetch("/v1/agents", { cache: "no-store" })
        .then((r) => (r.ok ? r.json() : { data: [] }))
        .then((body) => {
          const list = Array.isArray(body && body.data) ? body.data : [];
          return new Set(list.map((a) => a && a.name).filter(Boolean));
        })
        .catch(() => {
          agentNamesPromise = null;
          return new Set();
        });
    }
    return agentNamesPromise;
  }

  async function shortcutToolName(base) {
    const names = await fetchAgentNames();
    if (names.has(`mcp_shortcut_${base}`)) return `mcp_shortcut_${base}`;
    if (names.has(base)) return base;
    return null;
  }

  let shortcutDefaultsPromise = null;
  function fetchShortcutDefaults() {
    if (!shortcutDefaultsPromise) {
      shortcutDefaultsPromise = apiFetch("/api/integrations/shortcut/defaults")
        .then((body) => (body && body.data) || null)
        .catch(() => {
          shortcutDefaultsPromise = null;
          return null;
        });
    }
    return shortcutDefaultsPromise;
  }

  const agentSchemaPromises = new Map();
  function fetchAgentSchema(name) {
    if (!name) return Promise.resolve(null);
    if (!agentSchemaPromises.has(name)) {
      const promise = apiFetch(`/v1/agents/${encodeURIComponent(name)}/schema`)
        .then((body) => (body && body.parameters) || null)
        .catch(() => {
          agentSchemaPromises.delete(name);
          return null;
        });
      agentSchemaPromises.set(name, promise);
    }
    return agentSchemaPromises.get(name);
  }

  const SHORTCUT_ARG_ALIASES = {
    group: ["group_id", "team_id", "team", "group", "space_id"],
    workflow_state: ["workflow_state_id", "workflow_state", "state_id"],
    owner: ["owner_ids", "owner_id", "owners"],
    tasks: ["tasks", "checklist", "checklist_items"],
    link_url: ["link_url", "external_link_url", "external_links", "external_link"],
    link_verb: ["link_verb", "external_link_verb"],
  };

  function declaredArg(parameters, concept) {
    const props = (parameters && parameters.properties) || null;
    if (!props) return null;
    for (const alias of SHORTCUT_ARG_ALIASES[concept] || []) {
      if (Object.prototype.hasOwnProperty.call(props, alias)) return alias;
    }
    return null;
  }

  function argLiteral(parameters, key, value) {
    const props = (parameters && parameters.properties) || {};
    const prop = props[key] || {};
    if (prop.type === "array") return `["${value}"]`;
    if (prop.type === "integer" || prop.type === "number") return String(value);
    return `"${value}"`;
  }

  function prefetchStoriesPromptInputs() {
    fetchAgentNames();
    fetchShortcutDefaults();
    shortcutToolName("create_story").then((name) => fetchAgentSchema(name));
  }

  // The prompt embeds everything the row already knows (title,
  // branch, labels, CI, linked stories) so the LLM never has to call
  // a github_* read tool, and it is restricted to at most one
  // template-list call plus one story-create preview per draft —
  // no exploratory tool search. Tool names are resolved against the
  // live registry (see shortcutToolName above).
  async function storiesPromptFor(pr) {
    const templatesTool = await shortcutToolName("list_templates");
    const createTool = await shortcutToolName("create_story");
    const parameters = await fetchAgentSchema(createTool);
    const defaults = await fetchShortcutDefaults();
    const title = (pr.title || "").replace(/"/g, "\\\"");
    const labels = (pr.labels || [])
      .map((l) => (l && l.name) || String(l))
      .join(", ");
    const linked = pr.shortcut && Array.isArray(pr.shortcut.stories)
      ? pr.shortcut.stories.map((s) => `sc-${s.id}`).join(", ")
      : "";
    const groupKey = declaredArg(parameters, "group");
    const stateKey = declaredArg(parameters, "workflow_state");
    const ownerKey = declaredArg(parameters, "owner");
    const previewDeclared = Boolean(
      parameters &&
        parameters.properties &&
        Object.prototype.hasOwnProperty.call(parameters.properties, "preview"),
    );
    const defaultsBlock = [];
    if (createTool && defaults && defaults.configured) {
      const assignments = [];
      const unclaimed = [];
      if (parameters && defaults.group) {
        if (groupKey) {
          assignments.push(`\`${groupKey}\` = ${argLiteral(parameters, groupKey, defaults.group.id)}`);
        } else {
          unclaimed.push("the group");
        }
      }
      if (parameters && defaults.workflow_state) {
        if (stateKey) {
          assignments.push(
            `\`${stateKey}\` = ${argLiteral(parameters, stateKey, defaults.workflow_state.id)}`,
          );
        } else {
          unclaimed.push("the workflow state");
        }
      }
      if (parameters && defaults.owner) {
        if (ownerKey) {
          assignments.push(`\`${ownerKey}\` = ${argLiteral(parameters, ownerKey, defaults.owner.id)}`);
        } else {
          unclaimed.push("the owner");
        }
      }
      const guidance = [];
      if (parameters) {
        if (assignments.length) {
          guidance.push(
            `- Pass them to \`${createTool}\` as ${assignments.join(", ")} — these argument names are read from the tool's own schema; do not rename them.`,
          );
        }
        if (unclaimed.length) {
          guidance.push(
            `- \`${createTool}\` declares no argument for ${unclaimed.join(" / ")}: omit that setting instead of inventing a key.`,
          );
        }
        guidance.push(
          `- Any other argument the schema does not declare is dropped before the call, so a wrong key silently loses the setting.`,
        );
      } else {
        guidance.push(
          `- The tool schema could not be read: pass these values under the argument names its own schema declares, and never invent a key — an undeclared argument is dropped before the call.`,
        );
      }
      defaultsBlock.push(
        ``,
        `Resolved Shortcut defaults (the user's saved settings — apply them verbatim, do NOT ask the user for these):`,
        defaults.group
          ? `- group: id \`${defaults.group.id}\` (${defaults.group.name})`
          : `- group: not saved`,
        defaults.workflow_state
          ? `- workflow state: id \`${defaults.workflow_state.id}\` (${defaults.workflow_state.name})`
          : `- workflow state: not saved`,
        defaults.owner
          ? `- owner: id \`${defaults.owner.id}\` (@${defaults.owner.mention_name})`
          : `- owner: not saved`,
        ...guidance,
      );
    } else if (createTool) {
      defaultsBlock.push(
        `- The user's Shortcut defaults could not be resolved (integration not configured); if the request needs a group, workflow state or owner, ask the user.`,
      );
    }
    const tasksKey = declaredArg(parameters, "tasks");
    const linkUrlKey = declaredArg(parameters, "link_url");
    const linkVerbKey = declaredArg(parameters, "link_verb");
    const followUpToolsAllowed = Boolean(createTool) && (!tasksKey || !linkUrlKey);
    const checklistShape = (() => {
      const prop = ((parameters && parameters.properties) || {})[tasksKey] || {};
      const item = prop.items || {};
      if (item.type === "object" && (item.properties || {}).description) {
        const required = (item.required || []).includes("description");
        return `an array of objects like \`[{"description": "one action"}${
          required ? "" : ", …"
        }]\``;
      }
      return `an array of short strings, one per action`;
    })();
    const linkValue = argLiteral(parameters, linkUrlKey, pr.html_url || "");
    const followUpsBlock = [];
    if (createTool) {
      if (tasksKey) {
        followUpsBlock.push(
          `- Build the follow-up items as the native Shortcut checklist \`${tasksKey}\`: ${checklistShape}. Do not repeat them as markdown \`- [ ]\` lines in the description.`,
        );
      }
      if (linkUrlKey) {
        followUpsBlock.push(
          `- Attach the PR as a native external link: \`${linkUrlKey}\` = ${linkValue}${linkVerbKey ? `, \`${linkVerbKey}\` = "GitHub PR"` : ""}. Do not also paste it as a bare markdown link in the description.`,
        );
      }
      if (!tasksKey && !linkUrlKey) {
        followUpsBlock.push(
          `- \`${createTool}\` declares neither a checklist nor a link argument. After the story exists, attach the follow-ups with whichever of your tools takes a story id plus one checklist item description (one call per item) and, for "${pr.html_url || ""}", whichever takes a story id plus a url. If no such tool exists, put the checklist in the description as markdown \`- [ ]\` lines under a "Follow-ups" heading and include the PR url there.`,
        );
      } else if (tasksKey && !linkUrlKey) {
        followUpsBlock.push(
          `- The tool declares no link argument: put the PR url in the description.`,
        );
      } else if (!tasksKey && linkUrlKey) {
        followUpsBlock.push(
          `- The tool declares no checklist argument: put the follow-up items in the description as markdown \`- [ ]\` lines under a "Follow-ups" heading.`,
        );
      }
    }
    const lines = [
      `Draft ONE Shortcut follow-up story for the GitHub PR \`${prRef(pr)}\` "${title}" — a single story carrying the follow-up items as a checklist, never several stories.`,
      ``,
      `PR context — already fetched, do NOT call any github_* tool:`,
      `- url: ${pr.html_url || ""}`,
      `- branch: ${pr.head_ref || ""} → ${pr.base_ref || ""}`,
      `- author: ${pr.user || ""}`,
      labels ? `- labels: ${labels}` : null,
      pr.ci ? `- CI: ${pr.ci.state || "unknown"}` : null,
      linked ? `- already linked stories: ${linked} — do not duplicate them` : null,
      ``,
      `Rules:`,
      ...(createTool
        ? [
            `- The ONLY tools you may call: ${templatesTool ? `\`${templatesTool}\` (at most once, optional) and ` : ""} \`${createTool}\`${followUpToolsAllowed ? ", then, once the story exists, whichever of your tools attaches a checklist item or an external link to it" : ""}. Nothing else.`,
            previewDeclared
              ? `- Call \`${createTool}\` exactly ONCE — one story per PR, never multiple. Args: name, story_type, description, labels (optional), preview: true. NEVER preview: false in this turn — nothing is published.`
              : `- Call \`${createTool}\` exactly ONCE — one story per PR, never multiple. Args: name, story_type, description, labels (optional). This tool has no preview flag: the story is created immediately.`,
          ]
        : [
            `- No Shortcut tool is registered right now (neither \`mcp_shortcut_create_story\` nor \`shortcut_create_story\`). Say so, then list the follow-up checklist as plain markdown instead — do NOT call any other tool.`,
          ]),
      ...(createTool
        ? [
            `- story_type: infer it, never ask — title/labels say fix|bug → "bug", docs|chore|refactor → "chore", otherwise "feature".`,
            `- description: markdown, 3-6 lines, skeleton "Context: PR #N\\nWhy: …\\nAcceptance: …"${linkUrlKey ? "" : ", including the PR url"}.`,
            ...defaultsBlock,
            `- Do NOT set project_id / epic_id unless the user asks; ignore epic_candidates in responses.`,
            templatesTool
              ? `- Pass template: "<name>" only if a saved template from \`${templatesTool}\` clearly fits; otherwise omit it.`
              : `- No template-list tool is registered; omit the template arg.`,
            ...followUpsBlock,
            `- Write name and description in the language of this message.`,
          ]
        : []),
    ];
    return lines.filter(Boolean).join("\n");
  }

  function sortRows(rows, spec) {
    if (!spec) return rows;
    const { key, dir } = spec;
    const mul = dir === "asc" ? 1 : -1;
    const val = (pr) => {
      if (key === "author") return pr.user || "";
      return pr[key] ?? "";
    };
    return [...rows].sort((a, b) => {
      const va = val(a);
      const vb = val(b);
      if (typeof va === "number" && typeof vb === "number") {
        return (va - vb) * mul;
      }
      return String(va).localeCompare(String(vb)) * mul;
    });
  }

  // The CI column is only shown while the "CI status" checkbox is
  // ticked; the class on the table lets CSS hide both the header
  // cell and every row cell.
  function syncEnrichToView() {
    window.__nagentPrs?.setEnrich({ ci: enrichCi, stories: enrichStories });
  }

  function applyCiColumnVisibility() {
    syncEnrichToView();
    if (els.table) els.table.classList.toggle("prs-hide-ci", !enrichCi);
  }

  function showTableLoader(label) {
    window.__nagentPrs?.setTableState("loader", label);
  }

  function showTableError(message) {
    window.__nagentPrs?.setTableState("error", message);
  }

  function renderTable() {
    const rows = sortRows(lastRows, sortSpec);
    window.__nagentPrs?.setRows(rows);
    document.dispatchEvent(new CustomEvent("nagent:badges-refresh"));
  }

  // --- Progressive per-row enrichment (CI / Shortcut stories) -------
  //
  // Ticking "CI status" / "Stories" must not reload the whole table:
  // each row is fetched through its own per-PR endpoint with a small
  // concurrency pool, and the row's badge is swapped in place as the
  // answer arrives. `enrichGen` discards answers from a superseded
  // run (re-render, toggle off, new load).

  const ENRICH_CONCURRENCY = 4;

  function prEnrichPath(pr, kind, forceRefresh) {
    const [owner, repo] = String(pr.repo || "").split("/");
    const base = `${LIST_PATH}/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/${pr.number}/${kind}`;
    return forceRefresh ? `${base}?refresh=true` : base;
  }

  async function fetchPrEnrich(pr, kind, forceRefresh) {
    const body = await apiFetch(prEnrichPath(pr, kind, forceRefresh));
    const data = (body && body.data) || {};
    return kind === "ci" ? data.ci : data.shortcut;
  }

  function cancelEnrichments() {
    enrichGen += 1;
    for (const key of Object.keys(progressNotes)) delete progressNotes[key];
    renderStatusLine();
  }

  function kickEnrichments(forceRefresh) {
    enrichGen += 1;
    const gen = enrichGen;
    if (enrichCi) runProgressive(gen, "ci", forceRefresh);
    if (enrichStories) runProgressive(gen, "stories", forceRefresh);
  }

  async function runProgressive(gen, kind, forceRefresh) {
    const rows = lastRows.filter((pr) => pr.repo && pr.number != null);
    if (!rows.length) return;
    let done = 0;
    const label = kind === "ci" ? "CI" : "stories";
    const queue = rows.slice();
    const worker = async () => {
      while (queue.length) {
        const pr = queue.shift();
        if (gen !== enrichGen) return;
        try {
          const data = await fetchPrEnrich(pr, kind, forceRefresh);
          if (gen !== enrichGen) return;
          if (window.__nagentPrs) {
            if (kind === "ci") window.__nagentPrs.updateRow(rowKey(pr), { ci: data });
            else window.__nagentPrs.updateRow(rowKey(pr), { shortcut: data });
          }
        } catch (e) {
          if (gen !== enrichGen) return;
          if (window.__nagentPrs) {
            if (kind === "ci") {
              window.__nagentPrs.updateRow(rowKey(pr), { ci: { state: "unknown", detail: e.message } });
            } else {
              window.__nagentPrs.updateRow(rowKey(pr), { shortcutError: e.message });
            }
          }
        }
        done += 1;
        progressNotes[kind] = `${label} ${done}/${rows.length}`;
        renderStatusLine();
      }
    };
    await Promise.all(
      Array.from({ length: Math.min(ENRICH_CONCURRENCY, rows.length) }, () => worker()),
    );
    if (gen === enrichGen) {
      delete progressNotes[kind];
      renderStatusLine();
    }
  }

  function renderRepoFilter(repos) {
    if (!els.filter) return;
    const previous = currentRepo;
    els.filter.replaceChildren();
    const all = document.createElement("option");
    all.value = "";
    all.textContent = "All repositories";
    els.filter.appendChild(all);
    for (const repo of repos || []) {
      const opt = document.createElement("option");
      opt.value = repo;
      opt.textContent = repo;
      els.filter.appendChild(opt);
    }
    els.filter.value = repos && repos.includes(previous) ? previous : "";
    currentRepo = els.filter.value;
    if (els.filter.__comboApi) els.filter.__comboApi.refresh();
  }

  // Populate the account filter from GET …/accounts ("all" plus one
  // option per configured account name). Tokens are never part of
  // that response (AGENTS.md §6).
  async function renderAccountFilter() {
    if (!els.account) return;
    const previous = currentAccount || "all";
    try {
      const body = await apiFetch(ACCOUNTS_PATH);
      const accounts = (body && body.accounts) || [];
      els.account.replaceChildren();
      const all = document.createElement("option");
      all.value = "all";
      all.textContent = "All accounts";
      els.account.appendChild(all);
      for (const acc of accounts) {
        const opt = document.createElement("option");
        opt.value = acc.name;
        opt.textContent = acc.is_default ? `${acc.name} (default)` : acc.name;
        els.account.appendChild(opt);
      }
      els.account.value = accounts.some((a) => a.name === previous) || previous === "all"
        ? previous
        : "all";
      currentAccount = els.account.value;
      if (els.account.__comboApi) els.account.__comboApi.refresh();
    } catch {
      // Endpoint absent (older server / feature off): keep the
      // single "all" option already in the markup.
      if (!els.account.options.length) {
        const all = document.createElement("option");
        all.value = "all";
        all.textContent = "All accounts";
        els.account.appendChild(all);
      }
      els.account.value = "all";
      currentAccount = "all";
    }
  }

  // --- List ---------------------------------------------------------------
  //
  // SWR + single-flight: when rows are already on screen, a reload
  // (tab re-entry, filter change, Refresh) keeps them visible and only
  // shows a "Refreshing…" note — the table is never blanked. One
  // in-flight request per query key; a newer load aborts the older
  // one, and a generation counter stops a stale response from
  // rendering over a newer one.

  let listInFlight = null; // { key, promise }
  let listAbort = null;
  let listGen = 0;

  function listKey() {
    return [currentRepo, currentState, currentAccount, includeDrafts].join("|");
  }

  async function loadList(refresh) {
    if (!tabVisible || !els.tbody) return;
    const key = `${listKey()}|${refresh ? "refresh" : ""}`;
    if (listInFlight && listInFlight.key === key) return listInFlight.promise;
    if (listAbort) listAbort.abort();
    listAbort = new AbortController();
    const signal = listAbort.signal;
    const gen = ++listGen;
    const hadRows = lastRows.length > 0;
    if (hadRows) {
      setStatus("Refreshing…", "pending");
    } else {
      setStatus("Loading…", "pending");
      showTableLoader("Loading pull requests…");
    }
    const promise = (async () => {
      try {
        const q = new URLSearchParams();
        if (currentRepo) q.set("repo", currentRepo);
        q.set("state", currentState || "open");
        q.set("limit", "50");
        // Cross-account aggregation is the server default; send the
        // filter explicitly so a named account narrows the list.
        q.set("account", currentAccount || "all");
        if (includeDrafts) q.set("include_drafts", "true");
        // Refresh bypasses the server-side response cache so a
        // just-merged PR disappears immediately.
        if (refresh) q.set("refresh", "true");
        const body = await apiFetch(`${LIST_PATH}?${q.toString()}`, signal);
        if (gen !== listGen) return;
        const data = (body && body.data) || {};
        lastRows = data.prs || [];
        renderRepoFilter(data.repos);
        renderTable(data);
        const errs = data.repo_errors || [];
        const errNote = errs.length
          ? ` · ${errs.length} repo(s) unreachable (${errs
              .map((e) => (e.account ? `${e.repo} via ${e.account}` : e.repo))
              .join(", ")})`
          : "";
        setStatus(`${data.count || 0} of ${data.total ?? data.count ?? 0} pull requests${errNote}`, "ok");
        prefetchStoriesPromptInputs();
        // CI / story enrichment runs per row on top of the fresh list,
        // without another full reload.
        kickEnrichments(refresh === true);
      } catch (e) {
        if (gen !== listGen || signal.aborted) return;
        cancelEnrichments();
        const msg =
          e.status === 401
            ? "GitHub rejected the personal access token — reconnect the integration in Settings → Integrations."
            : e.status === 400
              ? e.message
              : `Failed to load pull requests: ${e.message}`;
        if (hadRows) {
          // Keep the stale rows on screen; the failure only shows in
          // the status line.
          setStatus(msg, "error");
        } else {
          showTableError(msg);
          setStatus(msg, "error");
        }
      }
    })();
    listInFlight = { key, promise };
    try {
      await promise;
    } finally {
      if (listInFlight && listInFlight.promise === promise) listInFlight = null;
    }
  }

  // --- Wiring -------------------------------------------------------------

  function onSortClick(th) {
    const key = th.dataset.sort;
    if (!key) return;
    if (sortSpec && sortSpec.key === key) {
      sortSpec = { key, dir: sortSpec.dir === "asc" ? "desc" : "asc" };
    } else {
      sortSpec = { key, dir: "asc" };
    }
    if (window.__nagentPrs) {
      window.__nagentPrs.setSortUi(sortSpec);
    } else {
      for (const other of els.table.querySelectorAll("th[data-sort]")) {
        other.removeAttribute("aria-sort");
      }
      th.setAttribute(
        "aria-sort",
        sortSpec.dir === "asc" ? "ascending" : "descending",
      );
    }
    renderTable();
  }

  function init() {
    if (!els.tbody) return; // view markup missing — nothing to do

    document.addEventListener("modechange", (e) => {
      if (e.detail && e.detail.mode === "prs" && tabVisible) {
        loadList();
      }
    });

    // Re-evaluate tab visibility whenever an integration is saved or
    // removed in the Settings view; if the PRs dashboard itself was
    // what changed (repo picker save), reload the table too.
    document.addEventListener("integrationsupdated", (e) => {
      refreshTabVisibility();
      if (tabVisible && (!e.detail || !e.detail.service || e.detail.service === "github")) {
        // Account add/remove changes the filter options too.
        renderAccountFilter().then(() => loadList());
      }
    });

    if (els.refresh) {
      els.refresh.addEventListener("click", () => loadList(true));
    }
    if (els.manageRepos) {
      els.manageRepos.addEventListener("click", () => {
        window.__nagentGithubRepoPicker?.open();
      });
    }
    if (els.filter) {
      els.filter.addEventListener("change", () => {
        currentRepo = els.filter.value;
        sortSpec = null;
        loadList();
      });
    }
    if (els.account) {
      els.account.addEventListener("change", () => {
        currentAccount = els.account.value || "all";
        sortSpec = null;
        loadList();
      });
    }
    if (els.state) {
      els.state.addEventListener("change", () => {
        currentState = els.state.value || "open";
        sortSpec = null;
        loadList();
      });
    }
    if (els.enrich) {
      els.enrich.addEventListener("change", () => {
        enrichCi = els.enrich.checked;
        // Show/hide the CI column with the checkbox, then enrich (or
        // clear) the currently rendered rows in place — no full list
        // reload, the table stays visible.
        applyCiColumnVisibility();
        if (!enrichCi) cancelEnrichments();
        renderTable();
        if (enrichCi) kickEnrichments(false);
      });
    }
    if (els.enrichStories) {
      els.enrichStories.addEventListener("change", () => {
        enrichStories = els.enrichStories.checked;
        syncEnrichToView();
        if (!enrichStories) cancelEnrichments();
        renderTable();
        if (enrichStories) kickEnrichments(false);
      });
    }
    if (els.drafts) {
      els.drafts.addEventListener("change", () => {
        includeDrafts = els.drafts.checked;
        sortSpec = null;
        loadList();
      });
    }
    if (els.table) {
      for (const th of els.table.querySelectorAll("th[data-sort]")) {
        th.addEventListener("click", () => onSortClick(th));
      }
    }

    // The CI column starts hidden (checkbox unticked by default).
    applyCiColumnVisibility();
    refreshTabVisibility();
    renderAccountFilter();
  }

  // Row action buttons rendered by the Vue table (github-prs-view.js)
  // dispatch this document-level event; guarded by a window expando
  // because `document` survives shell re-clones and must not be bound
  // twice.
  if (!window.__nagentPrsActionWired) {
    window.__nagentPrsActionWired = true;
    document.addEventListener("nagent:prs-action", (e) => {
      const { action, pr, button } = e.detail || {};
      if (!pr) return;
      if (action === "analyze") openInChat(analyzePromptFor(pr));
      else if (action === "stories") openStoriesPrompt(pr, button || null);
    });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
