import { store, chatRuntime } from "/static/store.js";
import { messagesEl, findViewMessageByToolCall, bumpRev, scrollMessagesToBottom } from "/static/chat/messages.js";
import { loadHistory, saveHistory } from "/static/chat-sessions.js";
import {
  conditionEmoji,
  detectWeatherMode,
  extractCountFromSummary,
  formatDate,
  formatDayShort,
  formatLocal,
  formatLocalTimestamp,
  pickWeatherDays,
  safeNum,
  safeStr,
  sanitizeDenyReason,
  formatToolDuration,
  toolIcon,
  toolIconSvg,
  webFetchCitation,
} from "/static/chat/text.js";
import { renderStoryPreviewCard } from "/static/chat/slash.js";
import { mountToolCard } from "/static/vue-components.js";
import { appendTurnChild, ensureTurnBlocks } from "/static/chat/turn-blocks.js";
import { renderSpecGateCard } from "/static/chat/specs.js";

const setStreamState = (...a) => chatRuntime.deps.setStreamState(...a);
const enqueueTurn = (...a) => chatRuntime.deps.enqueueTurn(...a);
const streamReply = (...a) => chatRuntime.deps.streamReply(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const ensureReplayButton = (...a) => chatRuntime.deps.ensureReplayButton(...a);
function inflight() { return chatRuntime.inflight; }

document.addEventListener("nagent:tool-decision", (e) => {
  const { toolCallId, toolName, kind, reason } = e.detail || {};
  if (toolCallId && kind) sendPermissionDecision(toolCallId, toolName || "", kind, reason || null);
});

document.addEventListener("nagent:tool-retry", (e) => {
  const { toolCallId } = e.detail || {};
  if (toolCallId) retryToolCall(toolCallId);
});

export function retryToolCall(toolCallId) {
  const sentinel = `[RETRY:${toolCallId}]`;
  clearRoundPaused();
  const sid = activeSessionId();
  if (!sid) return;
  enqueueTurn(() => streamReply(sid, sentinel));
}

function syncToolResultToRecord(toolCallId, patch) {
  const rec = findViewMessageByToolCall(toolCallId);
  if (!rec) return;
  if (!rec.tool_results) rec.tool_results = {};
  rec.tool_results[toolCallId] = { ...(rec.tool_results[toolCallId] || {}), ...patch };
  bumpRev();
}

function addCitationToRecord(toolCallId, citation) {
  if (!toolCallId || !citation || !citation.url) return;
  const rec = findViewMessageByToolCall(toolCallId);
  if (!rec) return;
  if (!Array.isArray(rec.citations)) rec.citations = [];
  if (rec.citations.some((c) => c && c.url === citation.url)) return;
  rec.citations.push(citation);
  bumpRev();
}

let denyPopoverSeq = 0;

function closeDenyReasonPopover() {
  document
    .querySelectorAll(".chat-approval-card__deny-popover")
    .forEach((el) => {
      if (typeof el._cleanup !== "function") return;
      el._cleanup();
      el.remove();
    });
}

function openDenyReasonPopover(anchorEl, onConfirm) {
  closeDenyReasonPopover();
  const host = anchorEl.closest(".chat-approval-card") || anchorEl.parentElement;
  if (!host) return;
  const seq = (denyPopoverSeq += 1);
  const popover = document.createElement("div");
  popover.className = "chat-approval-card__deny-popover";
  const choices = ["Sensitive data", "Bad timing", "Ask differently"];
  const radios = choices.map((label) => {
    const row = document.createElement("label");
    row.className = "chat-approval-card__deny-option";
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = `deny-reason-${seq}`;
    radio.value = label;
    const text = document.createElement("span");
    text.textContent = label;
    row.appendChild(radio);
    row.appendChild(text);
    popover.appendChild(row);
    return radio;
  });
  const freeText = document.createElement("input");
  freeText.type = "text";
  freeText.className = "chat-approval-card__deny-input";
  freeText.maxLength = 500;
  freeText.placeholder = "Optional detail…";
  popover.appendChild(freeText);
  const actions = document.createElement("div");
  actions.className = "chat-approval-card__deny-actions";
  const confirmBtn = document.createElement("button");
  confirmBtn.type = "button";
  confirmBtn.className =
    "chat-approval-card__button chat-approval-card__button--deny";
  confirmBtn.textContent = "Confirm denial";
  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "chat-approval-card__button";
  cancelBtn.textContent = "Cancel";
  actions.appendChild(confirmBtn);
  actions.appendChild(cancelBtn);
  popover.appendChild(actions);
  host.appendChild(popover);
  const anchorRect = anchorEl.getBoundingClientRect();
  const hostRect = host.getBoundingClientRect();
  popover.style.left = `${Math.max(0, anchorRect.left - hostRect.left)}px`;
  popover.style.top = `${anchorRect.bottom - hostRect.top + 4}px`;
  const onKeyDown = (e) => {
    if (e.key === "Escape") closeDenyReasonPopover();
  };
  const onDocClick = (e) => {
    if (popover.contains(e.target) || anchorEl.contains(e.target)) return;
    closeDenyReasonPopover();
  };
  popover._cleanup = () => {
    document.removeEventListener("keydown", onKeyDown);
    document.removeEventListener("click", onDocClick);
  };
  setTimeout(() => {
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("click", onDocClick);
  }, 0);
  confirmBtn.addEventListener("click", () => {
    const checked = radios.find((r) => r.checked);
    const free = freeText.value.trim();
    let reason = "";
    if (checked && free) reason = `${checked.value} — ${free}`;
    else if (checked) reason = checked.value;
    else if (free) reason = free;
    closeDenyReasonPopover();
    onConfirm(reason);
  });
  cancelBtn.addEventListener("click", () => {
    closeDenyReasonPopover();
  });
  freeText.focus();
}

export function appendApprovalCard(assistantEl, { toolCallId, toolName, prompt, args }) {
  if (!assistantEl) return null;

  const existing = assistantEl.querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (existing) existing.remove();
  const card = document.createElement("div");
  card.className = "chat-approval-card";
  card.dataset.toolId = toolCallId;
  card.dataset.state = "pending";

  const danger = (prompt && prompt.danger) || "low";
  card.dataset.danger = danger;

  const header = document.createElement("div");
  header.className = "chat-approval-card__header";
  const icon = document.createElement("span");
  icon.className = "chat-approval-card__icon";
  icon.textContent = danger === "high" ? "⛔" : (danger === "medium" ? "⚠️" : "🔐");
  const title = document.createElement("span");
  title.className = "chat-approval-card__title";
  title.textContent = (prompt && prompt.title) || "Autorisation requise";
  const toolChip = document.createElement("code");
  toolChip.className = "chat-approval-card__tool";
  toolChip.textContent = toolName;
  header.appendChild(icon);
  header.appendChild(title);
  header.appendChild(toolChip);
  card.appendChild(header);

  if (prompt && prompt.body) {
    const body = document.createElement("p");
    body.className = "chat-approval-card__body";
    body.textContent = prompt.body;
    card.appendChild(body);
  }

  if (prompt && Array.isArray(prompt.dropped) && prompt.dropped.length > 0) {
    const dropped = document.createElement("p");
    dropped.className = "chat-approval-card__dropped";
    const names = prompt.dropped.map((d) => (d && d.name) || "tool").join(", ");
    const count = prompt.dropped.length;
    dropped.textContent =
      count === 1
        ? `1 sibling tool call was dropped because this round paused for approval: ${names}.`
        : `${count} sibling tool calls were dropped because this round paused for approval: ${names}.`;
    card.appendChild(dropped);
  }

  if (args && Object.keys(args).length > 0) {
    const argsDetails = document.createElement("details");
    argsDetails.className = "chat-approval-card__args";
    const argsSummary = document.createElement("summary");
    argsSummary.textContent = "Arguments";
    argsDetails.appendChild(argsSummary);
    const argsPre = document.createElement("pre");
    argsPre.className = "chat-approval-card__args-pre";
    argsPre.textContent = JSON.stringify(args, null, 2);
    argsDetails.appendChild(argsPre);
    card.appendChild(argsDetails);
  }

  const buttons = document.createElement("div");
  buttons.className = "chat-approval-card__buttons";
  const allow = document.createElement("button");
  allow.type = "button";
  allow.className = "chat-approval-card__button chat-approval-card__button--allow";
  allow.textContent = "✓ Allow";
  allow.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "allow");
  });
  const always = document.createElement("button");
  always.type = "button";
  always.className = "chat-approval-card__button chat-approval-card__button--always";
  always.textContent = "✓ Always for this session";
  always.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "always");
  });
  const forever = document.createElement("button");
  forever.type = "button";
  forever.className = "chat-approval-card__button chat-approval-card__button--forever";
  forever.textContent = "✓ Always allow";
  if (prompt && prompt.permanent_allowed === false) forever.hidden = true;
  forever.addEventListener("click", () => {
    sendPermissionDecision(toolCallId, toolName, "permanent");
  });
  const deny = document.createElement("button");
  deny.type = "button";
  deny.className = "chat-approval-card__button chat-approval-card__button--deny";
  deny.textContent = "✕ Deny";
  deny.addEventListener("click", () => {
    openDenyReasonPopover(deny, (reason) => {
      sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
    });
  });
  buttons.appendChild(allow);
  buttons.appendChild(always);
  buttons.appendChild(forever);
  buttons.appendChild(deny);
  card.appendChild(buttons);

  const result = document.createElement("span");
  result.className = "chat-approval-card__result";
  card.appendChild(result);

  assistantEl._approvalCards = (assistantEl._approvalCards || []).filter(
    (c) => c !== existing && c.dataset.toolId !== toolCallId,
  );
  assistantEl._approvalCards.push(card);

  appendTurnChild(assistantEl, card);
  return card;
}

export function setApprovalCardState(toolCallId, kind, toolName, reason = null) {
  closeDenyReasonPopover();
  const card = messagesEl().querySelector(
    `.chat-approval-card[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (!card) return;
  card.dataset.state = "decided";
  const result = card.querySelector(".chat-approval-card__result");
  if (!result) return;
  result.className = "chat-approval-card__result";
  if (kind === "allow") {
    result.classList.add("chat-approval-card__result--allow");
    result.textContent = "✓ Action approved";
  } else if (kind === "always") {
    result.classList.add("chat-approval-card__result--always");
    result.textContent = `✓ Always allow \`${toolName}\` for this session`;
  } else if (kind === "permanent") {
    result.classList.add("chat-approval-card__result--forever");
    result.textContent = "✓ Always allow `" + toolName + "` — revocable in Settings → Tools";
  } else if (kind === "deny") {
    result.classList.add("chat-approval-card__result--deny");
    if (reason) {
      const short = reason.length > 80 ? `${reason.slice(0, 80)}…` : reason;
      result.textContent = `✕ Action denied — ${short}`;
    } else {
      result.textContent = "✕ Action denied";
    }
  }
}

function stripWorktreePrefix(path) {
  const m = String(path).match(/^worktrees\/[^/]+\/(.+)$/);
  return m ? m[1] : String(path);
}

export function describeTool(name, args, resultSummary) {
  if (name === "get_datetime") {
    const iso = args && typeof args === "object" ? args.iso : null;
    const tz = args && typeof args === "object" ? args.timezone : null;
    if (iso) {
      return `Maintenant : ${formatLocal(iso, tz)}`;
    }
    return "Date / heure actuelle";
  }
  if (name === "caldav_list_events") {
    const start = args && typeof args === "object" ? args.start : null;
    const end = args && typeof args === "object" ? args.end : null;
    if (start && end) {
      const count = extractCountFromSummary(resultSummary);
      const n = count != null ? `${count} event(s) ` : "events ";
      return `${n}from ${formatDate(start)} to ${formatDate(end)}`;
    }
    return "CalDAV event list";
  }
  if (name === "caldav_get_event") {
    return "Read a CalDAV event";
  }
  if (name === "caldav_create_event") {
    const summary = args && typeof args === "object" ? args.summary : null;
    return summary ? `Create "${summary}"` : "Create an event";
  }
  if (name === "web_fetch") {
    const url = args && typeof args === "object" ? args.url : null;
    return url ? String(url) : "Visit a URL";
  }
  if (name === "wikipedia") {
    const query = args && typeof args === "object" ? args.query : null;
    return query ? `Search: "${query}"` : "Wikipedia search";
  }
  if (name === "calculate") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Calculate: ${expr}` : "Calculate";
  }
  if (name === "unit_convert") {
    const expr = args && typeof args === "object" ? args.expression : null;
    return expr ? `Convert: ${expr}` : "Unit conversion";
  }
  if (name === "get_weather") {
    const loc = args && typeof args === "object" ? args.location : null;
    return loc ? `Weather: ${loc}` : "Weather (map above)";
  }
  if (name === "shortcut_create_story") {
    const storyName = args && typeof args === "object" ? args.name : null;
    const isPreview = args && typeof args === "object" && args.preview === true;
    if (isPreview) return storyName ? `Preview: "${storyName}"` : "Story preview";
    return storyName ? `Create: "${storyName}"` : "Create a story";
  }
  if (name === "dictionary") {
    const word = args && typeof args === "object" ? args.word : null;
    return word ? `Definition: ${word}` : "Definition";
  }
  if (name === "get_stock_quote") {
    const sym = args && typeof args === "object"
      ? (args.ticker ?? args.symbol)
      : null;
    return sym ? `Quote: ${sym}` : "Stock quote";
  }
  if (name === "local_read_file") {
    const path = args && typeof args === "object" ? args.path : null;
    if (path) {
      const offset = args.offset;
      const limit = args.limit;
      const window =
        Number.isInteger(offset) && Number.isInteger(limit)
          ? `:${offset}-${offset + limit}`
          : "";
      return `Read ${path}${window}`;
    }
    return "Read a file";
  }
  if (name === "local_write_file" || name === "local_edit_file"
      || name === "local_delete_file") {
    const path = args && typeof args === "object" ? args.path : null;
    const verb = name === "local_write_file" ? "Write"
      : name === "local_edit_file" ? "Edit" : "Delete";
    return path ? `${verb} ${stripWorktreePrefix(path)}` : "File operation";
  }
  if (name === "local_grep") {
    const pattern = args && typeof args === "object" ? args.pattern : null;
    const root = args && typeof args === "object" ? args.root : null;
    if (pattern) {
      return `Grep "${pattern}"${root ? ` in ${root}` : ""}`;
    }
    return "Search file contents";
  }
  if (name === "local_find_file") {
    const pattern = args && typeof args === "object" ? args.pattern : null;
    return pattern ? `Find "${pattern}"` : "Find files";
  }
  if (name === "local_list_files") {
    const root = args && typeof args === "object" ? args.root : null;
    return root ? `List ${root}` : "List files";
  }
  if (name === "local_exec") {
    const command = args && typeof args === "object" ? args.command : null;
    if (Array.isArray(command)) return `Exec: ${command.join(" ")}`;
    return command ? `Exec: ${command}` : "Run a command";
  }
  if (name === "search_tools") {
    const query = args && typeof args === "object" ? args.query : null;
    return query ? `Search tools: "${query}"` : "Tool catalog search";
  }
  if (name.startsWith("github_")) {
    const verb = name.slice("github_".length).replace(/_/g, " ");
    const path = args && typeof args === "object"
      ? (args.path ?? args.file ?? null)
      : null;
    return path ? `GitHub ${verb}: ${path}` : `GitHub ${verb}`;
  }
  if (name === "x_timeline") {
    return "X timeline (following)";
  }
  if (name === "read_document") {
    return "Read a document";
  }
  if (name === "config_doc") {
    return "Service catalog";
  }
  return name || "Tool";
}

function ensureToolsChip(assistantEl) {
  if (!assistantEl) return null;
  let chip = assistantEl._toolsChipEl;
  if (chip && chip.isConnected) return chip;
  const blocks = ensureTurnBlocks(assistantEl);
  chip = document.createElement("div");
  chip.className = "chat-turn-tools";
  chip.setAttribute("role", "button");
  chip.tabIndex = 0;
  chip.innerHTML = '<span class="chat-turn-tools__icon">\u{1F6E0}</span>'
    + '<span class="chat-turn-tools__count">0 tools</span>'
    + '<span class="chat-turn-tools__chev">\u25be</span>';
  chip.addEventListener("click", () => toggleAllToolCards(assistantEl));
  blocks.insertBefore(chip, blocks.firstChild);
  assistantEl._toolsChipEl = chip;
  return chip;
}

function toggleAllToolCards(assistantEl) {
  if (!assistantEl) return;
  const cards = assistantEl.querySelectorAll(".chat-tool-card");
  let anyClosed = false;
  cards.forEach((c) => {
    if (c.dataset.open !== "1") anyClosed = true;
  });
  cards.forEach((c) => {
    c.dataset.open = anyClosed ? "1" : "0";
  });
}

function updateToolsChip(assistantEl) {
  const chip = assistantEl?._toolsChipEl;
  if (!chip || !chip.isConnected) return;
  const hosts = assistantEl.querySelectorAll(".chat-tool-card-host[data-tool-id]");
  const countEl = chip.querySelector(".chat-turn-tools__count");
  if (countEl) {
    countEl.textContent = hosts.length <= 1
      ? `${hosts.length} tool`
      : `${hosts.length} tools`;
  }
  const waiting = assistantEl.querySelectorAll(
    '.chat-tool-card[data-state="needs-approval"]',
  ).length;
  chip.classList.toggle("chat-turn-tools--waiting", waiting > 0);
}

export function appendToolBubble(
  sessionId,
  { id, name, args, round },
  assistantEl,
) {
  if (assistantEl && id) {
    const existing = assistantEl.querySelector(
      `.chat-tool-card-host[data-tool-id="${CSS.escape(id)}"]`,
    );
    if (existing) return existing;
  }
  ensureToolsChip(assistantEl);
  const host = document.createElement("div");
  host.className = "chat-tool-card-host";
  const view = mountToolCard(host, {
    id,
    name,
    args: args ?? {},
    state: "pending",
    caption: describeTool(name, args),
    result: "…",
    icon: toolIcon(name),
    iconSvg: toolIconSvg(name),
    duration: null,
  });
  const entry = view ? host : null;
  if (!entry) return null;
  entry.dataset.toolId = id;
  entry.dataset.toolName = name;

  if (assistantEl) {
    appendTurnChild(assistantEl, entry);
  } else {
    messagesEl().appendChild(entry);
  }
  entry._view = view;
  entry._args = args ?? {};

  scrollMessagesToBottom();
  updateToolsChip(assistantEl);

  const inf = inflight();
  if (sessionId && assistantEl?.classList?.contains("chat-assistant")
      && inf && inf.sessionId === sessionId) {
    setAssistantToolPending(assistantEl, true);
  }

  if (sessionId && !entry.dataset.persisted) {
    entry.dataset.persisted = "1";
    const h = loadHistory(sessionId);
    const last = h[h.length - 1];
    if (last && last.role === "assistant"
        && !last.tool_calls && (last.content == null || last.content === "")) {
      last.tool_calls = [{
        id,
        type: "function",
        function: { name, arguments: JSON.stringify(args || {}) },
      }];
      h[h.length - 1] = last;
    } else {
      h.push({
        role: "assistant",
        content: "",
        tool_calls: [{
          id,
          type: "function",
          function: { name, arguments: JSON.stringify(args || {}) },
        }],
        ts: Date.now(),
      });
    }
    saveHistory(sessionId, h);
  }
  return entry;
}

function toolEntryState({ ok, needs_approval, prompt, decision }) {
  if (needs_approval && !decision) return "needs-approval";
  if (decision === "deny") return "denied";
  if (decision === "always") return "approved-always";
  if (decision === "permanent") return "approved-permanent";
  if (decision === "dropped") return "dropped";
  return ok ? "approved" : "errored";
}

export function resolveToolBubble(
  sessionId,
  { id, name, ok, summary, content, needs_approval, prompt, decision = null, duration_ms = null },
) {
  const entries = id
    ? messagesEl().querySelectorAll(`[data-tool-id="${CSS.escape(id)}"]`)
    : [];
  for (const entry of entries) {
    const view = entry._view;
    const args = entry._args ?? guessArgs(entry);
    const priorDecision = entry.dataset.decision || decision;
    const nextState = toolEntryState({ ok, needs_approval, prompt, decision: priorDecision });
    entry.dataset.state = nextState;
    if (view) {
      view.update({
        args: args ?? {},
        state: nextState,
        caption: describeTool(name, args, summary),
        result: String(content ?? ""),
        duration: Number.isFinite(duration_ms) ? formatToolDuration(duration_ms) : null,
      });
    }

    if (ok === true && name === "web_fetch") {
      const citation = webFetchCitation(args, content);
      if (citation) addCitationToRecord(id, citation);
    }

    if (needs_approval && prompt && !priorDecision) {
      const assistantEl = findAssistantBubble(entry);
      if (assistantEl) {
        appendApprovalCard(assistantEl, {
          toolCallId: id,
          toolName: name,
          prompt,
          args,
        });
      }
    } else if (!ok) {
      const assistantEl = findAssistantBubble(entry);
      if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
        setAssistantToolPending(assistantEl, false);
      }
    }
    scrollMessagesToBottom();

    if (ok && name === "get_weather") {
      try {
        const data = parseWeatherPayload(content);
        if (data) {
          const mode = detectWeatherMode(data);

          renderWeatherWidget(entry, data, mode);
          const inf = inflight();
          if (inf && inf.sessionId === sessionId) {
            inf.weatherFinalizeEl = entry;
          } else if (entry?.parentElement) {
            const assistantEl = entry.parentElement.closest(".chat-assistant");
            if (assistantEl) finalizeAssistantForToolResult(entry, assistantEl);
          }
        }
      } catch (e) {
        console.warn("weather widget render failed:", e);
      }
    }

    if (ok && name === "todo_write") {
      try {
        const parsed = JSON.parse(content);
        const data = parsed && parsed.data;
        if (data && Array.isArray(data.items)) {
          document.dispatchEvent(new CustomEvent("nagent:todo-updated", {
            detail: { items: data.items, progress: data.progress || "" },
          }));
        }
      } catch (e) {
        console.warn("todo card render failed:", e);
      }
    }

    if (ok && name === "spec_write") {
      try {
        const parsed = JSON.parse(content);
        const data = parsed && parsed.data;
        if (data && data.review_opened === true) {
          const assistantEl = findAssistantBubble(entry);
          if (assistantEl) {
            renderSpecGateCard(assistantEl, {
              id: data.spec_id || "",
              title: data.title || "",
              stage: data.stage || "spec_review",
            });
            scrollMessagesToBottom();
          }
        }
      } catch (e) {
        console.warn("spec gate card render failed:", e);
      }
    }

    if (ok && name === "shortcut_create_story") {
      try {
        const parsed = JSON.parse(content);
        if (parsed && parsed.data && parsed.data.preview === true) {
          renderStoryPreviewCard(entry, parsed.data);
        }
      } catch (e) {
        console.warn("story preview render failed:", e);
      }
    }

    if (ok && name === "local_edit_file") {
      try {
        const parsed = JSON.parse(String(content ?? ""));
        const data = parsed && parsed.data;
        if (data && typeof data === "object") {
          renderEditCard(entry, args, data);
        }
      } catch (e) {
        console.warn("edit card render failed:", e);
      }
    }

    if (ok && (name === "local_write_file" || name === "local_edit_file"
        || name === "local_delete_file" || name === "local_git_worktree")) {
      document.dispatchEvent(new CustomEvent("nagent:worktree-updated"));
    }
    updateToolsChip(findAssistantBubble(entry));
  }
  syncToolResultToRecord(id, {
    name: name || "",
    ok: ok === true,
    summary: summary || "",
    content: content == null ? "" : String(content),
    needs_approval: needs_approval === true,
    prompt: needs_approval ? prompt || null : null,
    decision: (entries[0] && entries[0].dataset.decision) || decision || undefined,
    duration_ms: Number.isFinite(duration_ms) ? duration_ms : undefined,
  });
  if (sessionId) {
    const h = loadHistory(sessionId);
    const row = {
      role: "tool",
      tool_call_id: id,
      name: name || "",
      content: content == null ? "" : String(content),
      summary: summary || "",
      needs_approval: needs_approval === true,
      prompt: needs_approval ? prompt || null : null,
      decision: (entries[0] && entries[0].dataset.decision) || decision || undefined,
      duration_ms: Number.isFinite(duration_ms) ? duration_ms : undefined,
      ts: Date.now(),
    };
    const idx = id
      ? h.findIndex((r) => r && r.role === "tool" && r.tool_call_id === id)
      : -1;
    if (idx !== -1) {
      if (row.decision == null) row.decision = h[idx].decision;
      h[idx] = { ...h[idx], ...row };
      if (h[idx].decision == null) delete h[idx].decision;
    } else {
      h.push(row);
    }
    saveHistory(sessionId, h);
  }
}

function guessArgs(entry) {
  if (!entry) return null;
  const id = entry.dataset.toolId;
  const name = entry.dataset.toolName;
  const assistantEl = entry.closest(".chat-assistant");
  const sid = assistantEl?.dataset?.sessionId;
  if (sid && id) {
    const h = loadHistory(sid);
    for (let i = h.length - 1; i >= 0; i -= 1) {
      const msg = h[i];
      if (msg && msg.role === "assistant" && Array.isArray(msg.tool_calls)) {
        const tc = msg.tool_calls.find((t) => t && t.id === id);
        if (tc && tc.function) {
          try {
            const parsed = JSON.parse(tc.function.arguments || "{}");
            return parsed;
          } catch (_e) {
            return null;
          }
        }
      }
    }
  }
  return name ? {} : null;
}

export function sendPermissionDecision(toolCallId, toolName, kind, reason = null) {
  let sentinel;
  if (kind === "allow") sentinel = `[APPROVE:${toolCallId}]`;
  else if (kind === "always") sentinel = `[APPROVE_ALWAYS:${toolName}]`;
  else if (kind === "permanent") sentinel = `[APPROVE_PERMANENT:${toolName}]`;
  else if (kind === "deny") {
    const cleanReason = reason ? sanitizeDenyReason(reason) : "";
    sentinel = cleanReason
      ? `[DENY:${toolCallId}|${cleanReason}]`
      : `[DENY:${toolCallId}]`;
  } else return;

  const entry = messagesEl().querySelector(
    `.chat-tool-card-host[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (entry) {
    const decidedState = kind === "deny" ? "denied"
      : kind === "always" ? "approved-always"
      : kind === "permanent" ? "approved-permanent" : "approved";
    entry.dataset.decision = kind === "allow" ? "allow"
      : kind === "always" ? "always"
      : kind === "permanent" ? "permanent" : "deny";
    entry._view?.update({ state: decidedState });
    const card = entry.querySelector(".chat-tool-card");
    if (card) card.dataset.state = decidedState;
  }

  setApprovalCardState(toolCallId, kind, toolName, reason);

  clearRoundPaused();

  const sid = activeSessionId();
  if (!sid) return;
  const h = loadHistory(sid);
  let decided = false;
  for (const row of h) {
    if (row && row.role === "tool" && row.tool_call_id === toolCallId) {
      row.needs_approval = false;
      row.decision = kind;
      decided = true;
    }
  }
  if (decided) saveHistory(sid, h);
  syncToolResultToRecord(toolCallId, { needs_approval: false, decision: kind });
  enqueueTurn(() => streamReply(sid, sentinel));
}

export function applyRoundPaused(evt) {
  const root = document.getElementById("chat-root") || document.body;
  root.dataset.paused = "true";
  store.chat.paused = true;
  store.chat.pauseReason = (evt && evt.reason) || "";

  const streamingAssistant = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (streamingAssistant) {
    streamingAssistant
      .querySelectorAll('.chat-tool-card[data-state="pending"]')
      .forEach((card) => {
        card.dataset.state = "cancelled";
        const host = card.closest(".chat-tool-card-host");
        host?._view?.update({
          state: "cancelled",
          caption: "⏸ interrompu (round en pause)",
        });
      });
    updateToolsChip(streamingAssistant);
  }

  const assistantEl = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
  }
  setStreamState(null);
}

export function clearRoundPaused() {
  const root = document.getElementById("chat-root") || document.body;
  delete root.dataset.paused;
  store.chat.paused = false;
  store.chat.pauseReason = "";

  const assistantEl = messagesEl().querySelector(
    ".chat-message.chat-assistant.chat-message--streaming",
  );
  if (assistantEl) {
    assistantEl.querySelectorAll(".chat-loader").forEach((l) => l.remove());
    assistantEl.classList.remove("chat-message--streaming");
    ensureReplayButton(assistantEl);
  }
}

export function renderWeatherWidget(parentEl, data, mode) {
  if (!parentEl || !messagesEl().contains(parentEl)) return null;

  const details = parentEl.closest(".chat-tool-card-host")
    || parentEl.closest(".chat-tool-bubble");
  const assistantEl = details?.parentElement?.closest(".chat-assistant");
  if (!assistantEl) {
    return null;
  }

  const tracked = (assistantEl._weatherCards || []).find((c) => c && c.isConnected);
  if (tracked) tracked.remove();
  const card = buildWeatherCard(data, mode);
  if (!card) return null;

  if (details && details.parentElement?.classList?.contains("turn-blocks")) {
    details.parentElement.insertBefore(card, details.nextSibling);
  } else {
    appendTurnChild(assistantEl, card);
  }

  if (!assistantEl._weatherCards) assistantEl._weatherCards = [];
  assistantEl._weatherCards.push(card);
  scrollMessagesToBottom();
  return card;
}

export function buildWeatherCard(data, mode) {
  const location = data?.location || {};
  const current = data?.current || null;
  const days = pickWeatherDays(data, mode);

  const card = document.createElement("div");
  card.className = `chat-weather-card chat-weather-card--${mode}`;

  const header = document.createElement("div");
  header.className = "chat-weather-card__header";
  const cityEl = document.createElement("span");
  cityEl.className = "chat-weather-card__city";
  cityEl.textContent = safeStr(location.name) || "—";
  header.appendChild(cityEl);
  const asOf = document.createElement("span");
  asOf.className = "chat-weather-card__asof";
  asOf.textContent = `· ${formatLocalTimestamp(safeStr(location.localtime))}`;
  header.appendChild(asOf);
  if (mode !== "current" && safeStr(location.localtime)) {
    const dateLabel = document.createElement("span");
    dateLabel.className = "chat-weather-card__date";
    const requested = safeStr(data.requested_date);
    dateLabel.textContent = requested
      || formatDayShort(safeStr(location.localtime), safeStr(location.timezone));
    header.appendChild(dateLabel);
  }
  card.appendChild(header);

  if (mode === "current" && current) {
    const hero = document.createElement("div");
    hero.className = "chat-weather-card__hero";
    const iconEl = document.createElement("span");
    iconEl.className = "chat-weather-card__icon";
    iconEl.textContent = conditionEmoji(safeNum(current.condition_code));
    hero.appendChild(iconEl);
    const body = document.createElement("div");
    body.className = "chat-weather-card__hero-body";
    const tempEl = document.createElement("div");
    tempEl.className = "chat-weather-card__temp";
    tempEl.textContent = `${safeNum(current.temp_c)} °C`;
    body.appendChild(tempEl);
    const condEl = document.createElement("div");
    condEl.className = "chat-weather-card__condition";
    condEl.textContent = safeStr(current.condition) || "—";
    body.appendChild(condEl);
    hero.appendChild(body);

    const metaEl = document.createElement("div");
    metaEl.className = "chat-weather-card__meta";
    const feelsItem = makeMetaItem("Feels like", `${safeNum(current.feels_like_c)} °C`);
    if (feelsItem) metaEl.appendChild(feelsItem);
    if (current.humidity) {
      metaEl.appendChild(makeMetaItem("Humidity", `${safeNum(current.humidity)} %`));
    }
    if (current.uv) {
      metaEl.appendChild(makeMetaItem("UV", String(safeNum(current.uv))));
    }
    if (current.pressure_mb) {
      metaEl.appendChild(makeMetaItem("Pression", `${safeNum(current.pressure_mb)} hPa`));
    }
    card.appendChild(hero);
    if (metaEl.childElementCount > 0) card.appendChild(metaEl);

    if (current.wind_kmh) {
      const windEl = document.createElement("div");
      windEl.className = "chat-weather-card__wind";
      const windIcon = document.createElement("span");
      windIcon.className = "chat-weather-card__wind-icon";
      windIcon.textContent = "\u{1F32C}"; 
      windEl.appendChild(windIcon);
      const dir = safeStr(current.wind_dir);
      if (dir && cardinalToDegrees(dir) != null) {
        const arrow = document.createElement("span");
        arrow.className = "chat-weather-card__wind-dir";
        arrow.textContent = "\u2191"; 
        arrow.setAttribute("style", `transform: rotate(${cardinalToDegrees(dir)}deg); display:inline-block;`);
        windEl.appendChild(arrow);
      }
      const valEl = document.createElement("span");
      valEl.className = "chat-weather-card__wind-value";
      valEl.textContent = `${safeNum(current.wind_kmh)} km/h`;
      windEl.appendChild(valEl);
      if (dir) {
        const cardinal = document.createElement("span");
        cardinal.className = "chat-weather-card__wind-cardinal";
        cardinal.textContent = dir;
        windEl.appendChild(cardinal);
      }
      card.appendChild(windEl);
    }
  }

  if (days.length > 0) {
    const strip = document.createElement("div");
    strip.className = "chat-weather-card__days";
    for (const day of days) {
      const cell = document.createElement("div");
      cell.className = "chat-weather-card__day";
      const label = document.createElement("div");
      label.className = "chat-weather-card__day-label";
      label.textContent = formatDayShort(safeStr(day.date), safeStr(location.timezone));
      cell.appendChild(label);
      const dayIcon = document.createElement("div");
      dayIcon.className = "chat-weather-card__day-icon";
      dayIcon.textContent = conditionEmoji(safeNum(day.condition_code));
      cell.appendChild(dayIcon);
      const hi = document.createElement("div");
      hi.className = "chat-weather-card__day-hi";
      hi.textContent = `${safeNum(day.t_max_c)}° / ${safeNum(day.t_min_c)}°`;
      cell.appendChild(hi);
      const precip = document.createElement("div");
      const rainPct = safeNum(day.chance_of_rain);
      precip.className = "chat-weather-card__day-precip" + (rainPct >= 30 ? " chat-weather-card__day-precip--wet" : "");
      precip.textContent = rainPct > 0 ? `pluie ${rainPct}%` : "—";
      cell.appendChild(precip);
      strip.appendChild(cell);
    }
    card.appendChild(strip);
  }

  return card;
}

function makeMetaItem(label, value) {
  const wrap = document.createElement("span");
  wrap.className = "chat-weather-card__meta-item";
  const lbl = document.createElement("span");
  lbl.className = "chat-weather-card__meta-label";
  lbl.textContent = label;
  const val = document.createElement("span");
  val.className = "chat-weather-card__meta-value";
  val.textContent = value;
  wrap.appendChild(lbl);
  wrap.appendChild(val);
  return wrap;
}

const CARDINAL_TO_DEG = {
  N: 0, NNE: 22.5, NE: 45, ENE: 67.5,
  E: 90, ESE: 112.5, SE: 135, SSE: 157.5,
  S: 180, SSW: 202.5, SW: 225, WSW: 247.5,
  W: 270, WNW: 292.5, NW: 315, NNW: 337.5,
};
function cardinalToDegrees(s) {
  return Object.prototype.hasOwnProperty.call(CARDINAL_TO_DEG, s)
    ? CARDINAL_TO_DEG[s]
    : null;
}

export function setAssistantToolPending(assistantEl, loading) {
  if (!assistantEl) return;
  const placeholder = assistantEl.querySelector(".chat-message__tool-loading");
  if (loading) {
    const reasoning = assistantEl.querySelector(".chat-message__reasoning");
    if (reasoning) reasoning.open = false;
    if (placeholder) return;
  assistantEl.classList.add("chat-message--tool-pending");
  const el = document.createElement("div");
  el.className = "chat-message__tool-loading";
  el.textContent = "Preparing the response…";
  appendTurnChild(assistantEl, el);

  assistantEl._toolLoadingEl = el;
  return;
}
  assistantEl.classList.remove("chat-message--tool-pending");
  if (placeholder) placeholder.remove();
  assistantEl._toolLoadingEl = null;
}

export function findAssistantBubble(el) {
  let cur = el?.parentElement;
  while (cur && !cur.classList?.contains("chat-assistant")) {
    cur = cur.parentElement;
  }
  return cur || null;
}

export function finalizeAssistantForToolResult(toolBubble, assistantEl) {
  if (!assistantEl) {
    assistantEl = findAssistantBubble(toolBubble);
  }
  if (!assistantEl) return;
  setAssistantToolPending(assistantEl, false);
  const text = (assistantEl.textContent || "").trim();

  const isShort = text.length > 0 && text.length <= 120 && !text.includes("\n");
  if (isShort) {
    scrollMessagesToBottom();
    return;
  }
  assistantEl.classList.add("chat-message--weather-replaced");

  assistantEl.classList.add("chat-message--widget-only");

  const blocks = ensureTurnBlocks(assistantEl);
  const keep = new Set();
  for (const child of Array.from(blocks.children)) {
    if (child.classList?.contains("chat-tool-card-host")
        || child.classList?.contains("chat-weather-card")) {
      keep.add(child);
    }
  }
  for (const child of Array.from(blocks.children)) {
    if (!keep.has(child)) child.remove();
  }
  const hint = document.createElement("span");
  hint.className = "chat-message__weather-hint";
  hint.textContent = "\u{1F324} Details below.";

  const card = assistantEl.querySelector(".chat-weather-card");
  if (card && card.parentElement === blocks) {
    blocks.insertBefore(hint, card);
  } else {
    blocks.appendChild(hint);
  }
  scrollMessagesToBottom();
}

export function parseWeatherPayload(content) {
  if (!content) return null;
  let parsed;
  try {
    parsed = JSON.parse(String(content));
  } catch (_e) {
    return null;
  }
  if (!parsed || typeof parsed !== "object") return null;
  const inner = (parsed.data && typeof parsed.data === "object")
    ? parsed.data
    : parsed;
  if (!inner.location || typeof inner.location !== "object") return null;
  return inner;
}

const EDIT_DIFF_LINE_CAP = 160;
const EDIT_DIFF_SIDE_LINE_CAP = 6;

function appendEditDiffLines(pre, text, modifier, prefix) {
  if (!text) return;
  const lines = text.split("\n");
  const shown = lines.slice(0, EDIT_DIFF_SIDE_LINE_CAP);
  for (const line of shown) {
    const span = document.createElement("span");
    span.className = `chat-edit-card__line chat-edit-card__line--${modifier}`;
    const clipped = line.length > EDIT_DIFF_LINE_CAP
      ? `${line.slice(0, EDIT_DIFF_LINE_CAP)}…`
      : line;
    span.textContent = `${prefix}${clipped}`;
    pre.appendChild(span);
  }
  if (lines.length > shown.length) {
    const more = document.createElement("span");
    more.className = "chat-edit-card__line chat-edit-card__line--more";
    more.textContent = `… ${lines.length - shown.length} more line(s)`;
    pre.appendChild(more);
  }
}

export function buildEditCard(args, data) {
  const rawPath = safeStr(data?.path) || safeStr(args?.path);
  if (!rawPath) return null;
  const path = stripWorktreePrefix(rawPath);
  const card = document.createElement("div");
  card.className = "chat-edit-card";

  const head = document.createElement("div");
  head.className = "chat-edit-card__head";
  const slash = path.lastIndexOf("/");
  const fileEl = document.createElement("span");
  fileEl.className = "chat-edit-card__file";
  fileEl.textContent = slash >= 0 ? path.slice(slash + 1) : path;
  fileEl.title = rawPath;
  head.appendChild(fileEl);
  if (slash > 0) {
    const dirEl = document.createElement("span");
    dirEl.className = "chat-edit-card__dir";
    dirEl.textContent = path.slice(0, slash);
    head.appendChild(dirEl);
  }
  card.appendChild(head);

  const meta = document.createElement("div");
  meta.className = "chat-edit-card__meta";
  const replacements = safeNum(data?.replacements, 0);
  const countEl = document.createElement("span");
  countEl.textContent = replacements === 1
    ? "1 replacement"
    : `${replacements} replacements`;
  meta.appendChild(countEl);
  if (data?.replace_all === true || args?.replace_all === true) {
    const allEl = document.createElement("span");
    allEl.textContent = "all occurrences";
    meta.appendChild(allEl);
  }
  const before = safeNum(data?.size_before, -1);
  const after = safeNum(data?.size_after, -1);
  if (before >= 0 && after >= 0) {
    const sizeEl = document.createElement("span");
    sizeEl.textContent = `${before} B → ${after} B`;
    meta.appendChild(sizeEl);
    const delta = after - before;
    if (delta !== 0) {
      const deltaEl = document.createElement("span");
      deltaEl.className = delta > 0 ? "diff-add" : "diff-del";
      deltaEl.textContent = `${delta > 0 ? "+" : ""}${delta} B`;
      meta.appendChild(deltaEl);
    }
  }
  card.appendChild(meta);

  const oldText = safeStr(args?.old_string);
  const newText = safeStr(args?.new_string);
  if (oldText || newText) {
    const diff = document.createElement("pre");
    diff.className = "chat-edit-card__diff";
    appendEditDiffLines(diff, oldText, "del", "-");
    appendEditDiffLines(diff, newText, "add", "+");
    card.appendChild(diff);
  }
  return card;
}

export function renderEditCard(entry, args, data) {
  if (!entry || !messagesEl().contains(entry)) return null;
  const assistantEl = findAssistantBubble(entry);
  if (!assistantEl) return null;
  if (entry._editCardEl && entry._editCardEl.isConnected) {
    entry._editCardEl.remove();
  }
  const card = buildEditCard(args, data);
  if (!card) return null;
  if (entry.parentElement?.classList?.contains("turn-blocks")) {
    entry.parentElement.insertBefore(card, entry.nextSibling);
  } else {
    appendTurnChild(assistantEl, card);
  }
  entry._editCardEl = card;
  scrollMessagesToBottom();
  return card;
}
