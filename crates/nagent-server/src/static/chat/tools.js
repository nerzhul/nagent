import { store, chatRuntime } from "/static/store.js";
import { messagesEl, findViewMessageByToolCall, bumpRev } from "/static/chat/messages.js";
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
  toolIcon,
  truncateSummary,
} from "/static/chat/text.js";
import { renderStoryPreviewCard } from "/static/chat/slash.js";

const setStreamState = (...a) => chatRuntime.deps.setStreamState(...a);
const enqueueTurn = (...a) => chatRuntime.deps.enqueueTurn(...a);
const streamReply = (...a) => chatRuntime.deps.streamReply(...a);
const activeSessionId = () => chatRuntime.deps.activeSessionId();
const ensureReplayButton = (...a) => chatRuntime.deps.ensureReplayButton(...a);
function inflight() { return chatRuntime.inflight; }

if (!document.__nagentToolDecisionWired) {
  document.__nagentToolDecisionWired = true;
  document.addEventListener("nagent:tool-decision", (e) => {
    const { toolCallId, toolName, kind, reason } = e.detail || {};
    if (toolCallId && kind) sendPermissionDecision(toolCallId, toolName || "", kind, reason || null);
  });
}

function syncToolResultToRecord(toolCallId, patch) {
  const rec = findViewMessageByToolCall(toolCallId);
  if (!rec) return;
  if (!rec.tool_results) rec.tool_results = {};
  rec.tool_results[toolCallId] = { ...(rec.tool_results[toolCallId] || {}), ...patch };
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
  const host =
    anchorEl.closest(".chat-approval-card, .chat-approval-modal") ||
    anchorEl.parentElement;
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

  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }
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
    const sym = args && typeof args === "object" ? args.symbol : null;
    return sym ? `Quote: ${sym}` : "Stock quote";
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

export function ensureToolsFooter(assistantEl) {
  if (!assistantEl) return null;
  let footer = assistantEl._toolsFooterEl;
  if (footer && footer.isConnected) return footer;
  footer = document.createElement("details");
  footer.className = "chat-message__tools-summary";
  footer.open = true;
  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-message__tools-icon";
  icon.textContent = "\u{1F6E0}";
  const label = document.createElement("span");
  label.className = "chat-message__tools-label";
  label.textContent = "Tools used";
  const status = document.createElement("span");
  status.className = "chat-message__tools-status";
  status.textContent = "…";
  summary.appendChild(icon);
  summary.appendChild(label);
  summary.appendChild(status);
  footer.appendChild(summary);
  const list = document.createElement("div");
  list.className = "chat-message__tools-list";
  footer.appendChild(list);
  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(footer, replayBtn);
  } else {
    assistantEl.appendChild(footer);
  }
  assistantEl._toolsFooterEl = footer;
  footer._listEl = list;
  return footer;
}

export function updateToolsSummaryLabel(footer) {
  if (!footer) return;
  const list = footer._listEl;
  const entries = list ? list.querySelectorAll(".chat-message__tool-entry") : [];
  let pending = 0;
  entries.forEach((entry) => {
    if (entry.dataset.state === "needs-approval" || entry.dataset.state === "pending") {
      pending += 1;
    }
  });
  const label = footer.querySelector(".chat-message__tools-label");
  const status = footer.querySelector(".chat-message__tools-status");
  const count = entries.length;
  if (label) {
    label.textContent = count <= 1
      ? "1 tool used"
      : `${count} tools used`;
  }
  if (status) {
    status.textContent = pending > 0
      ? `· ${pending} awaiting approval`
      : (count > 0 ? "✓" : "…");
  }
}

export function appendToolBubble(
  sessionId,
  { id, name, args, index },
  assistantEl,
) {
  if (assistantEl && id) {
    const existing = assistantEl.querySelector(
      `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"]`,
    );
    if (existing) return existing;
  }
  const footer = ensureToolsFooter(assistantEl);
  const list = footer ? footer._listEl : null;
  const entry = document.createElement("details");
  entry.className = "chat-message__tool-entry chat-message__tool-usage";
  entry.dataset.toolId = id;
  entry.dataset.toolName = name;
  entry.dataset.state = "pending";
  entry.open = false;

  const summary = document.createElement("summary");
  const icon = document.createElement("span");
  icon.className = "chat-tool-icon";
  icon.textContent = toolIcon(name);
  const nameEl = document.createElement("span");
  nameEl.className = "chat-tool-name";
  nameEl.textContent = name;
  const statusEl = document.createElement("span");
  statusEl.className = "chat-tool-status";
  statusEl.textContent = "⏳";
  const captionEl = document.createElement("span");
  captionEl.className = "chat-tool-caption";
  captionEl.textContent = describeTool(name, args);
  summary.appendChild(icon);
  summary.appendChild(nameEl);
  summary.appendChild(statusEl);
  summary.appendChild(captionEl);
  entry.appendChild(summary);

  const body = document.createElement("div");
  body.className = "chat-tool-body";
  const argsDetails = document.createElement("details");
  argsDetails.className = "chat-tool-args";
  const argsSummary = document.createElement("summary");
  argsSummary.textContent = "Arguments";
  argsDetails.appendChild(argsSummary);
  const argsPre = document.createElement("pre");
  argsPre.textContent = JSON.stringify(args ?? {}, null, 2);
  argsDetails.appendChild(argsPre);
  body.appendChild(argsDetails);
  const resultDetails = document.createElement("details");
  resultDetails.className = "chat-tool-result";
  const resultSummary = document.createElement("summary");
  resultSummary.textContent = "Result";
  resultDetails.appendChild(resultSummary);
  const resultPre = document.createElement("pre");
  resultPre.textContent = "…";
  resultDetails.appendChild(resultPre);
  body.appendChild(resultDetails);
  entry.appendChild(body);

  if (list) {
    list.appendChild(entry);
  } else if (assistantEl) {
    const replayBtn = assistantEl.querySelector(".chat-message-replay");
    if (replayBtn) {
      assistantEl.insertBefore(entry, replayBtn);
    } else {
      assistantEl.appendChild(entry);
    }
  } else {
    messagesEl().appendChild(entry);
  }
  entry._resultPre = resultPre;
  entry._captionEl = captionEl;
  entry._statusEl = statusEl;
  entry._argsPre = argsPre;

  if (assistantEl && !assistantEl._toolUsageEls) {
    assistantEl._toolUsageEls = [];
  }
  if (assistantEl) {
    assistantEl._toolUsageEls.push(entry);
  }
  messagesEl().scrollTop = messagesEl().scrollHeight;
  updateToolsSummaryLabel(footer);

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

export function resolveToolBubble(
  sessionId,
  { id, name, ok, summary, content, needs_approval, prompt, decision = null },
) {
  const entries = id
    ? messagesEl().querySelectorAll(
        `details.chat-message__tool-entry[data-tool-id="${CSS.escape(id)}"], ` +
        `details.chat-message__tool-usage[data-tool-id="${CSS.escape(id)}"]`,
      )
    : [];
  for (const entry of entries) {
    const div = entry; 
    const statusEl = entry._statusEl || entry.querySelector(".chat-tool-status");
    const captionEl = entry._captionEl || entry.querySelector(".chat-tool-caption");
    const resultPre = entry._resultPre || entry.querySelector(".chat-tool-result pre");
    if (resultPre) resultPre.textContent = String(content ?? "");
    if (statusEl) {
      if (needs_approval) {
        statusEl.textContent = "⚠ Autorisation requise";
      } else if (ok) {
        statusEl.textContent = `✓ ${truncateSummary(summary)}`;
      } else {
        statusEl.textContent = `⚠ ${truncateSummary(summary)}`;
      }
    }
    if (captionEl) {
      captionEl.textContent = describeTool(name, guessArgs(entry), summary);
    }

    const priorDecision = entry.dataset.decision || decision;
    if (needs_approval && !priorDecision) {
      entry.dataset.state = "needs-approval";
    } else if (priorDecision === "deny") {
      entry.dataset.state = "denied";
    } else if (priorDecision === "always") {
      entry.dataset.state = "approved-always";
    } else if (priorDecision === "permanent") {
      entry.dataset.state = "approved-permanent";
    } else {
      entry.dataset.state = ok ? "approved" : "errored";
    }

    if (needs_approval && prompt && !priorDecision) {
      const assistantEl = findAssistantBubble(entry);
      if (assistantEl) {
        appendApprovalCard(assistantEl, {
          toolCallId: id,
          toolName: name,
          prompt,
          args: guessArgs(entry),
        });
      }
    } else {
      if (!ok) {
        entry.open = false;
        const assistantEl = findAssistantBubble(entry);
        if (assistantEl?.classList?.contains("chat-message--tool-pending")) {
          setAssistantToolPending(assistantEl, false);
        }
      }
    }
    messagesEl().scrollTop = messagesEl().scrollHeight;

    if (ok && name === "get_weather") {
      try {
        const data = parseWeatherPayload(content);
        if (data) {
          const mode = detectWeatherMode(data);

          renderWeatherWidget(div, data, mode);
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

    if (ok && name === "shortcut_create_story") {
      try {
        const parsed = JSON.parse(content);
        if (parsed && parsed.data && parsed.data.preview === true) {
          renderStoryPreviewCard(div, parsed.data);
        }
      } catch (e) {
        console.warn("story preview render failed:", e);
      }
    }
    const footer = entry?.closest(".chat-message__tools-summary");
    updateToolsSummaryLabel(footer);
  }
  syncToolResultToRecord(id, {
    name: name || "",
    ok: ok === true,
    summary: summary || "",
    content: content == null ? "" : String(content),
    needs_approval: needs_approval === true,
    prompt: needs_approval ? prompt || null : null,
    decision: (entries[0] && entries[0].dataset.decision) || decision || undefined,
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
    `.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"], ` +
    `.chat-message__tool-usage[data-tool-id="${CSS.escape(toolCallId)}"]`,
  );
  if (entry) {
    entry.dataset.decision = kind === "allow" ? "allow"
      : kind === "always" ? "always"
      : kind === "permanent" ? "permanent" : "deny";
    entry.dataset.state = kind === "deny" ? "denied"
      : kind === "always" ? "approved-always"
      : kind === "permanent" ? "approved-permanent" : "approved";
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

export function openApprovalModal(prompt, toolCallId, toolName) {
  const dialog = document.getElementById("chat-approval-modal");
  if (!dialog) return;

  const titleEl = dialog.querySelector(".chat-approval-modal__title");
  const bodyEl = dialog.querySelector(".chat-approval-modal__body");
  if (titleEl) titleEl.textContent = prompt.title;
  if (bodyEl) bodyEl.textContent = prompt.body;

  const dangerEl = dialog.querySelector(".chat-approval-modal__danger");
  if (dangerEl) {
    dangerEl.textContent = prompt.danger;
  }
  dialog.classList.add("dialog");
  dialog.classList.add("chat-approval-modal");

  dialog.dataset.promptTitle = prompt.title;
  dialog.dataset.promptBody = prompt.body;
  dialog.dataset.danger = prompt.danger;
  dialog.querySelector(".chat-approval-modal__tool-name").textContent =
    toolName;
  dialog.querySelector(".chat-approval-modal__button--allow").textContent =
    "✓ Allow";
  dialog.querySelector(".chat-approval-modal__button--always").textContent =
    "✓ Always for this session";
  dialog.querySelector(".chat-approval-modal__button--deny").textContent =
    "✕ Deny";

  const entry = document.querySelector(
    `.details.chat-message__tool-entry[data-tool-id="${CSS.escape(toolCallId)}"]`
  );
  if (entry) {
    entry.dataset.state = "pending";
    dialog.classList.add("dialog");
  }

  const closeBtn = dialog.querySelector(".chat-approval-modal__button--deny");
  if (closeBtn) {
    closeBtn.addEventListener("click", () => {
      openDenyReasonPopover(closeBtn, (reason) => {
        dialog.dataset.state = "closed";
        dialog.classList.remove("dialog");
        sendPermissionDecision(toolCallId, toolName, "deny", reason || null);
      });
    });
  }

  dialog.addEventListener("click", (e) => {
    if (e.target === dialog) {
      sendPermissionDecision(toolCallId, toolName, "deny");
    }
  });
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
      .querySelectorAll('.chat-message__tool-entry[data-state="pending"]')
      .forEach((entry) => {
        entry.dataset.state = "cancelled";
        const statusEl = entry._statusEl
          || entry.querySelector(".chat-tool-status");
        if (statusEl) statusEl.textContent = "⏸ interrompu (round en pause)";
      });
    updateToolsSummaryLabel(streamingAssistant._toolsFooterEl);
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

  const details = parentEl.closest("details.chat-message__tool-usage")
    || parentEl.closest("details.chat-message__tool-entry")
    || parentEl.closest(".chat-tool-bubble");
  const assistantEl = details?.parentElement?.closest(".chat-assistant");
  if (!assistantEl) {
    return null;
  }

  const tracked = (assistantEl._weatherCards || []).find((c) => c && c.isConnected);
  if (tracked) tracked.remove();
  const card = buildWeatherCard(data, mode);
  if (!card) return null;

  const replayBtn = assistantEl.querySelector(".chat-message-replay");
  if (replayBtn) {
    assistantEl.insertBefore(card, replayBtn);
  } else {
    assistantEl.appendChild(card);
  }

  if (!assistantEl._weatherCards) assistantEl._weatherCards = [];
  assistantEl._weatherCards.push(card);
  messagesEl().scrollTop = messagesEl().scrollHeight;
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
    el.textContent = "Preparing the response\u2026";
    assistantEl.appendChild(el);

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
    messagesEl().scrollTop = messagesEl().scrollHeight;
    return;
  }
  assistantEl.classList.add("chat-message--weather-replaced");

  assistantEl.classList.add("chat-message--widget-only");

  const keep = new Set();
  for (const child of Array.from(assistantEl.children)) {
    if (child.classList?.contains("chat-message__tool-usage")
        || child.classList?.contains("chat-weather-card")
        || child.classList?.contains("chat-message-replay")) {
      keep.add(child);
    }
  }
  for (const child of Array.from(assistantEl.children)) {
    if (!keep.has(child)) assistantEl.removeChild(child);
  }
  const hint = document.createElement("span");
  hint.className = "chat-message__weather-hint";
  hint.textContent = "\u{1F324} Details below.";

  const card = assistantEl.querySelector(".chat-weather-card");
  if (card) {
    assistantEl.insertBefore(hint, card);
  } else {
    assistantEl.appendChild(hint);
  }
  messagesEl().scrollTop = messagesEl().scrollHeight;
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
