import {
  createApp,
  h,
  reactive,
  ref,
  computed,
  nextTick,
  onMounted,
  onUnmounted,
} from "/static/vendor/vue/vue.esm-browser.prod.js";
import { safeHostOf } from "/static/chat/text.js";
import { settledReasoningLabel } from "/static/chat/reasoning.js";
import { ensureKatex } from "/static/vendor-lazy.js";
import { parseToolRich, buildEditCard, buildExecCard } from "/static/chat/tool-cards.js";

const RETRYABLE_TOOL_STATES = new Set([
  "approved",
  "approved-always",
  "approved-permanent",
  "errored",
  "denied",
]);

export const Modal = {
  props: {
    open: { type: Boolean, default: false },
    dialogClass: { type: String, default: "" },
    labelledBy: { type: String, default: "" },
  },
  emits: ["close"],
  template: `
    <dialog ref="dlg" :class="dialogClass" :aria-labelledby="labelledBy || null"
            @cancel.prevent="$emit('close')" @click.self="$emit('close')">
      <form method="dialog" class="nagent-modal-form" @submit.prevent>
        <header class="nagent-modal-header">
          <h2 class="nagent-modal-title"><slot name="title" /></h2>
          <button type="button" class="nagent-modal-close" aria-label="Close"
                  @click="$emit('close')">×</button>
        </header>
        <div class="nagent-modal-body"><slot /></div>
        <div class="nagent-modal-actions"><slot name="actions" /></div>
      </form>
    </dialog>`,
  watch: {
    open: {
      immediate: true,
      handler(v) {
        const d = this.$refs.dlg;
        if (!d) return;
        if (v && !d.open) d.showModal();
        else if (!v && d.open) d.close();
      },
    },
  },
};

export function escapeHtml(text) {
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

const LATEX_CMD = /\\[a-zA-Z]+/;

export function normalizeMathDelimiters(text) {
  text = text.replace(
    /\[\s*\n([\s\S]*?)\n\s*\](?!\s*\()/g,
    (m, inner) => (LATEX_CMD.test(inner) ? `\\[\n${inner}\n\\]` : m),
  );
  text = text.replace(
    /(?<!\\)\[(\s*\\[a-zA-Z][\s\S]*?)\](?!\s*\()/g,
    (_m, inner) => `\\[${inner}\\]`,
  );
  return text;
}

export function sanitizeHtml(html) {
  if (typeof window.DOMPurify?.sanitize === "function") {
    return window.DOMPurify.sanitize(String(html), { ADD_ATTR: ["target", "rel"] });
  }
  return escapeHtml(html);
}

export function markdownToHtml(text) {
  if (!text) return "";
  const normalized = normalizeMathDelimiters(String(text));
  if (
    typeof window.marked?.parse === "function" &&
    typeof window.DOMPurify?.sanitize === "function"
  ) {
    const raw = window.marked.parse(normalized, { breaks: true, gfm: true });
    return window.DOMPurify.sanitize(raw, { ADD_ATTR: ["target", "rel"] });
  }
  return escapeHtml(normalized).replace(/\n/g, "<br>");
}

export function decorateSafeLinks(root) {
  for (const a of root.querySelectorAll("a[href]")) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
}

const KATEX_RENDER_OPTIONS = {
  delimiters: [
    { left: "$$", right: "$$", display: true },
    { left: "$", right: "$", display: false },
    { left: "\\\\(", right: "\\\\)", display: false },
    { left: "\\\\[", right: "\\\\]", display: true },
  ],
  throwOnError: false,
};

const MATH_HINT = /\$\$|\\[\(\[]|\$[^\s$](?:[^$]*?[^\s$])?\$/;

const mathScheduledRoots = new WeakSet();

export function renderMathInDom(root) {
  if (!root) return;
  if (typeof window.renderMathInElement !== "function") {
    if (!mathScheduledRoots.has(root)) {
      const text = typeof root.textContent === "string" ? root.textContent : "";
      if (MATH_HINT.test(text)) {
        mathScheduledRoots.add(root);
        ensureKatex(() => renderMathInDom(root));
      }
    }
    return;
  }
  try {
    window.renderMathInElement(root, KATEX_RENDER_OPTIONS);
  } catch (e) {
    console.warn("KaTeX render failed:", e);
  }
}

export const SafeHtml = {
  props: {
    html: { type: String, default: "" },
    tag: { type: String, default: "div" },
  },
  computed: {
    sanitized() {
      return sanitizeHtml(this.html);
    },
  },
  template: `<component :is="tag" v-html="sanitized"></component>`,
};

export const Markdown = {
  props: {
    source: { type: String, default: "" },
    tag: { type: String, default: "div" },
    math: { type: Boolean, default: true },
  },
  computed: {
    html() {
      return markdownToHtml(this.source);
    },
  },
  watch: {
    html: {
      immediate: true,
      handler() {
        nextTick(() => {
          if (this.math) renderMathInDom(this.$el);
          decorateSafeLinks(this.$el);
        });
      },
    },
  },
  template: `<component :is="tag" v-html="html"></component>`,
};

export const ReasoningDetails = {
  props: {
    text: { type: String, default: "" },
    durationMs: { type: Number, default: null },
  },
  computed: {
    label() {
      return settledReasoningLabel(this.durationMs);
    },
  },
  template: `
    <details class="chat-message__reasoning" data-live="false">
      <summary>
        <span class="rz__icon" aria-hidden="true">
          <svg class="rz__spark" viewBox="0 0 24 24" width="13" height="13" aria-hidden="true" focusable="false">
            <path fill="currentColor"
                  d="M12 3.2l1.9 4.7 4.7 1.9-4.7 1.9L12 16.9l-1.9-5.2-4.7-1.9 4.7-1.9L12 3.2zM18.4 15.2l.9 2.2 2.2.9-2.2.9-.9 2.2-.9-2.2-2.2-.9 2.2-.9.9-2.2z"/>
          </svg>
        </span>
        <span class="rz__label">{{ label }}</span>
        <span class="rz__chev" aria-hidden="true">›</span>
      </summary>
      <div class="chat-message__reasoning-body" tabindex="0"
           aria-label="Model reasoning">{{ text }}</div>
    </details>`,
};

const ToolRichResult = {
  props: {
    name: { type: String, default: "" },
    args: { type: Object, default: () => ({}) },
    result: { type: String, default: "" },
  },
  computed: {
    rich() {
      return parseToolRich(this.name, this.result);
    },
  },
  watch: {
    rich: {
      immediate: true,
      handler() {
        this.$nextTick(() => this.rebuild());
      },
    },
    args() {
      this.$nextTick(() => this.rebuild());
    },
  },
  methods: {
    rebuild() {
      const host = this.$el;
      if (!host) return;
      host.textContent = "";
      const rich = this.rich;
      if (!rich) return;
      const card = rich.kind === "edit"
        ? buildEditCard(this.args, rich.data)
        : buildExecCard(rich.data);
      if (card) host.appendChild(card);
    },
  },
  template: `<div class="chat-tool-rich" v-show="!!rich"></div>`,
};

export const ToolEntry = {
  props: {
    entry: { type: Object, required: true },
  },
  components: { ToolRichResult },
  computed: {
    argsJson() {
      return JSON.stringify(this.entry.args ?? {}, null, 2);
    },
    canRetry() {
      return RETRYABLE_TOOL_STATES.has(this.entry.state);
    },
    resultText() {
      return String(this.entry.result ?? "");
    },
    richResult() {
      return parseToolRich(this.entry.name, this.resultText);
    },
  },
  methods: {
    retry() {
      document.dispatchEvent(new CustomEvent("nagent:tool-retry", {
        detail: { toolCallId: this.entry.id, toolName: this.entry.name },
      }));
    },
  },
  template: `
    <details class="chat-message__tool-entry chat-tool-event"
             :data-tool-id="entry.id" :data-state="entry.state">
      <summary>
        <span class="chat-tool-icon">{{ entry.icon }}</span>
        <span class="chat-tool-name">{{ entry.name }}</span>
        <span v-if="entry.duration" class="chat-tool-duration">{{ entry.duration }}</span>
        <span class="chat-tool-caption">{{ entry.caption }}</span>
      </summary>
      <div class="chat-tool-body">
        <details class="chat-tool-args"><summary>Arguments</summary><pre>{{ argsJson }}</pre></details>
        <ToolRichResult :name="entry.name" :args="entry.args" :result="resultText" />
        <pre class="chat-tool-result" v-if="!richResult">{{ entry.result }}</pre>
        <button v-if="canRetry" type="button" class="chat-tool-retry" data-tool-retry
                aria-label="Retry this tool call" title="Retry this tool call"
                @click.stop="retry">↻ Retry</button>
      </div>
    </details>`,
};

export const ToolsFooter = {
  components: { ToolEntry },
  props: {
    entries: { type: Array, default: () => [] },
  },
  computed: {
    label() {
      const c = this.entries.length;
      return c <= 1 ? "1 tool used" : `${c} tools used`;
    },
    status() {
      const pending = this.entries.filter(
        (e) => e.state === "needs-approval" || e.state === "pending",
      ).length;
      if (pending > 0) return `· ${pending} awaiting approval`;
      return this.entries.length > 0 ? "✓" : "…";
    },
  },
  template: `
    <details class="chat-message__tools-summary">
      <summary>
        <span class="chat-message__tools-icon">🛠</span>
        <span class="chat-message__tools-label">{{ label }}</span>
        <span class="chat-message__tools-status">{{ status }}</span>
      </summary>
      <div class="chat-message__tools-list">
        <ToolEntry v-for="e in entries" :key="e.id" :entry="e" />
      </div>
    </details>`,
};

export const ToolCard = {
  props: {
    card: { type: Object, required: true },
  },
  components: { ToolRichResult },
  data() {
    return { expanded: false };
  },
  methods: {
    toggleOpen() {
      const root = this.$el;
      if (!root) return;
      root.dataset.open = root.dataset.open === "1" ? "0" : "1";
    },
    retry() {
      document.dispatchEvent(new CustomEvent("nagent:tool-retry", {
        detail: { toolCallId: this.card.id, toolName: this.card.name },
      }));
    },
  },
  computed: {
    canRetry() {
      return RETRYABLE_TOOL_STATES.has(this.card.state);
    },
    argsJson() {
      try {
        return JSON.stringify(this.card.args ?? {}, null, 2);
      } catch (_e) {
        return String(this.card.args ?? "");
      }
    },
    resultText() {
      return String(this.card.result ?? "");
    },
    richResult() {
      return parseToolRich(this.card.name, this.resultText);
    },
    resultClipped() {
      const t = this.resultText;
      if (t.length > 2048) return true;
      return t.split("\n").length > 40;
    },
    resultPreview() {
      const t = this.resultText;
      if (!this.resultClipped || this.expanded) return t;
      const lines = t.split("\n");
      let out = lines.length > 40 ? lines.slice(0, 40).join("\n") : t;
      if (out.length > 2048) out = out.slice(0, 2048);
      return out;
    },
    stateMark() {
      const s = this.card.state;
      if (s === "approved" || s === "approved-always" || s === "approved-permanent") {
        return "✓";
      }
      if (s === "errored") return "✗";
      if (s === "denied") return "✕";
      if (s === "dropped" || s === "cancelled") return "⏸";
      if (s === "needs-approval") return "⚠";
      return "";
    },
  },
  template: `
    <div class="chat-tool-card" :data-tool-id="card.id" :data-state="card.state">
      <div class="chat-tool-card__header" @click="toggleOpen">
        <span class="chat-tool-card__spinner" v-if="card.state === 'pending'"></span>
        <span class="chat-tool-card__icon" v-if="card.iconSvg" v-html="card.iconSvg"></span>
        <span class="chat-tool-card__emoji" v-else>{{ card.icon }}</span>
        <code class="chat-tool-card__name">{{ card.name }}</code>
        <span class="chat-tool-card__duration" v-if="card.duration">{{ card.duration }}</span>
        <span class="chat-tool-card__caption">{{ card.caption }}</span>
        <span class="chat-tool-card__mark" v-if="stateMark">{{ stateMark }}</span>
        <button v-if="canRetry" type="button" class="chat-tool-card__retry" data-tool-retry
                aria-label="Retry this tool call" title="Retry this tool call"
                @click.stop="retry">↻</button>
        <span class="chat-tool-card__chev">›</span>
      </div>
      <div class="chat-tool-card__body">
        <details class="chat-tool-card__args">
          <summary>Arguments</summary>
          <pre>{{ argsJson }}</pre>
        </details>
        <ToolRichResult :name="card.name" :args="card.args" :result="resultText" />
        <pre class="chat-tool-card__result" v-if="!richResult">{{ resultPreview }}</pre>
        <button type="button" class="chat-tool-card__more"
                v-if="resultClipped && !expanded && !richResult"
                @click.stop="expanded = true">Show more</button>
      </div>
    </div>`,
};

export const ApprovalCard = {
  props: {
    toolCallId: { type: String, required: true },
    toolName: { type: String, default: "" },
    prompt: { type: Object, default: null },
    args: { type: Object, default: null },
    state: { type: String, default: "pending" },
    resultText: { type: String, default: "" },
    resultClass: { type: String, default: "" },
  },
  data() {
    return { denyOpen: false, denyChoice: "", denyReason: "", popStyle: {} };
  },
  computed: {
    danger() {
      return (this.prompt && this.prompt.danger) || "low";
    },
    icon() {
      return this.danger === "high" ? "⛔" : this.danger === "medium" ? "⚠️" : "🔐";
    },
    title() {
      return (this.prompt && this.prompt.title) || "Autorisation requise";
    },
    hasArgs() {
      return !!this.args && Object.keys(this.args).length > 0;
    },
    argsJson() {
      return JSON.stringify(this.args ?? {}, null, 2);
    },
    permanentAllowed() {
      return !(this.prompt && this.prompt.permanent_allowed === false);
    },
    droppedText() {
      const d = this.prompt && this.prompt.dropped;
      if (!Array.isArray(d) || d.length === 0) return "";
      const names = d.map((x) => (x && x.name) || "tool").join(", ");
      return d.length === 1
        ? `1 sibling tool call was dropped because this round paused for approval: ${names}.`
        : `${d.length} sibling tool calls were dropped because this round paused for approval: ${names}.`;
    },
    choices() {
      return ["Sensitive data", "Bad timing", "Ask differently"];
    },
  },
  methods: {
    decide(kind, reason = null) {
      document.dispatchEvent(new CustomEvent("nagent:tool-decision", {
        detail: {
          toolCallId: this.toolCallId,
          toolName: this.toolName,
          kind,
          reason,
        },
      }));
    },
    openDeny(ev) {
      const r = ev.currentTarget.getBoundingClientRect();
      this.popStyle = {
        position: "fixed",
        left: `${Math.max(0, r.left)}px`,
        top: `${r.bottom + 4}px`,
      };
      this.denyOpen = true;
    },
    confirmDeny() {
      const free = this.denyReason.trim();
      let reason = "";
      if (this.denyChoice && free) reason = `${this.denyChoice} — ${free}`;
      else if (this.denyChoice) reason = this.denyChoice;
      else if (free) reason = free;
      this.denyOpen = false;
      this.denyChoice = "";
      this.denyReason = "";
      this.decide("deny", reason || null);
    },
    cancelDeny() {
      this.denyOpen = false;
    },
  },
  template: `
    <div class="chat-approval-card" :data-tool-id="toolCallId" :data-state="state" :data-danger="danger">
      <div class="chat-approval-card__header">
        <span class="chat-approval-card__icon">{{ icon }}</span>
        <span class="chat-approval-card__title">{{ title }}</span>
        <code class="chat-approval-card__tool">{{ toolName }}</code>
      </div>
      <p v-if="prompt && prompt.body" class="chat-approval-card__body">{{ prompt.body }}</p>
      <p v-if="droppedText" class="chat-approval-card__dropped">{{ droppedText }}</p>
      <details v-if="hasArgs" class="chat-approval-card__args">
        <summary>Arguments</summary>
        <pre class="chat-approval-card__args-pre">{{ argsJson }}</pre>
      </details>
      <div class="chat-approval-card__buttons">
        <button type="button" class="chat-approval-card__button chat-approval-card__button--allow" data-tool-action="allow" @click="decide('allow')">✓ Allow</button>
        <button type="button" class="chat-approval-card__button chat-approval-card__button--always" data-tool-action="always" @click="decide('always')">✓ Always for this session</button>
        <button v-if="permanentAllowed" type="button" class="chat-approval-card__button chat-approval-card__button--forever" data-tool-action="permanent" @click="decide('permanent')">✓ Always allow</button>
        <button type="button" class="chat-approval-card__button chat-approval-card__button--deny" data-tool-action="deny" @click="openDeny">✕ Deny</button>
      </div>
      <span class="chat-approval-card__result" :class="resultClass">{{ resultText }}</span>
      <Teleport to="body">
        <div v-if="denyOpen" class="chat-approval-card__deny-popover" :style="popStyle">
          <label v-for="c in choices" :key="c" class="chat-approval-card__deny-option">
            <input type="radio" name="deny-reason" :value="c" v-model="denyChoice" />
            <span>{{ c }}</span>
          </label>
          <input type="text" class="chat-approval-card__deny-input" maxlength="500"
                 placeholder="Optional detail…" v-model="denyReason" />
          <div class="chat-approval-card__deny-actions">
            <button type="button" class="chat-approval-card__button chat-approval-card__button--deny" @click="confirmDeny">Confirm denial</button>
            <button type="button" class="chat-approval-card__button" @click="cancelDeny">Cancel</button>
          </div>
        </div>
      </Teleport>
    </div>`,
};

export const MessageActions = {
  props: {
    role: { type: String, required: true },
    messageId: { type: String, required: true },
    canRegenerate: { type: Boolean, default: false },
    replayVisible: { type: Boolean, default: true },
    replaying: { type: Boolean, default: false },
    copied: { type: String, default: "" },
    pinned: { type: Boolean, default: false },
  },
  computed: {
    copyClass() {
      if (this.copied === "ok") return "chat-message-copy--flash-ok";
      if (this.copied === "fail") return "chat-message-copy--flash-fail";
      return "";
    },
    copyLabel() {
      if (this.copied === "ok") return "Copied";
      if (this.copied === "fail") return "Copy failed";
      return this.role === "assistant" ? "Copy as Markdown" : "Copy message text";
    },
    pinLabel() {
      return this.pinned ? "Unpin this message" : "Pin this message";
    },
  },
  methods: {
    act(action) {
      document.dispatchEvent(new CustomEvent("nagent:message-action", {
        detail: { action, messageId: this.messageId },
      }));
    },
  },
  template: `
    <button v-if="role === 'assistant' && replayVisible" type="button"
            class="chat-message-replay" :class="{ 'chat-message-replay--playing': replaying }"
            data-action="replay"
            :aria-label="replaying ? 'Stop replay' : 'Replay this message aloud'"
            :title="replaying ? 'Stop replay' : 'Replay this message aloud'"
            @click.stop="act('replay')">
      <svg class="chat-message-replay-icon-idle" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <path d="M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77 0-4.28-2.99-7.86-7-8.77z" fill="currentColor"/>
      </svg>
      <svg class="chat-message-replay-icon-playing" viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor"/>
      </svg>
    </button>
    <button type="button" class="chat-message-pin" :class="{ 'chat-message-pin--on': pinned }"
            data-action="pin" :aria-label="pinLabel" :title="pinLabel"
            @click.stop="act('pin')">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <path d="M12 17.27L18.18 21l-1.64-7.03L22 9.24l-7.19-.61L12 2 9.19 8.63 2 9.24l5.46 4.73L5.82 21z"
              :fill="pinned ? 'currentColor' : 'none'" stroke="currentColor" stroke-width="2"
              stroke-linejoin="round"/>
      </svg>
    </button>
    <button type="button" class="chat-message-copy" :class="copyClass" data-action="copy"
            :aria-label="copyLabel" :title="copyLabel" @click.stop="act('copy')">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <path d="M19 2h-4.18C14.4.84 13.3 0 12 0s-2.4.84-2.82 2H5C3.9 2 3 2.9 3 4v16c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm-7 0c.55 0 1 .45 1 1s-.45 1-1 1-1-.45-1-1 .45-1 1-1zm2 18H7v-2h7v2zm3-4H7v-2h10v2zm0-4H7V10h10v2z" fill="currentColor"/>
      </svg>
    </button>
    <button v-if="role === 'user'" type="button" class="chat-message-edit-pencil" data-action="edit"
            aria-label="Edit this message" title="Edit this message" @click.stop="act('edit')">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <path d="M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25zM20.71 7.04c.39-.39.39-1.02 0-1.41l-2.34-2.34a.9959.9959 0 0 0-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z" fill="currentColor"/>
      </svg>
    </button>
    <button v-if="role === 'assistant' && canRegenerate" type="button" class="chat-message-regenerate"
            data-action="regenerate" aria-label="Regenerate the last reply"
            title="Regenerate the last reply" @click.stop="act('regenerate')">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true">
        <path d="M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z" fill="currentColor"/>
      </svg>
    </button>
    <button v-if="role === 'assistant'" type="button" class="chat-message-fork" data-action="fork"
            aria-label="Fork the conversation from this message" title="Fork from here" @click.stop="act('fork')">
      <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"
           fill="none" stroke="currentColor" stroke-width="2"
           stroke-linecap="round" stroke-linejoin="round">
        <line x1="6" y1="3" x2="6" y2="15"/>
        <circle cx="18" cy="6" r="3"/>
        <circle cx="6" cy="18" r="3"/>
        <path d="M18 9a9 9 0 0 1-9 9"/>
      </svg>
    </button>`,
};

export const EditMessageForm = {
  props: {
    messageId: { type: String, required: true },
    initial: { type: String, default: "" },
    error: { type: String, default: "" },
  },
  data() {
    return { text: this.initial };
  },
  computed: {
    canSave() {
      return this.text.trim().length > 0;
    },
    rows() {
      return Math.min(8, Math.max(1, this.text.split("\n").length));
    },
  },
  methods: {
    save() {
      if (!this.canSave) return;
      document.dispatchEvent(new CustomEvent("nagent:message-edit", {
        detail: { messageId: this.messageId, text: this.text },
      }));
    },
    cancel() {
      document.dispatchEvent(new CustomEvent("nagent:message-edit-cancel", {
        detail: { messageId: this.messageId },
      }));
    },
    onKey(e) {
      if (e.key === "Escape") {
        e.preventDefault();
        this.cancel();
      } else if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        this.save();
      }
    },
    autosize() {
      const ta = this.$refs.ta;
      if (!ta) return;
      ta.style.height = "auto";
      ta.style.height = `${Math.min(ta.scrollHeight, 320)}px`;
    },
  },
  mounted() {
    this.$refs.ta?.focus();
    this.autosize();
  },
  template: `
    <form class="chat-message-edit-form" @submit.prevent="save">
      <textarea ref="ta" v-model="text" :rows="rows" aria-label="Edited message"
                @keydown="onKey" @input="autosize"></textarea>
      <span class="chat-message-edit-form-hint" aria-hidden="true">Enter to save · Shift+Enter for newline · Esc to cancel</span>
      <p v-if="error" class="chat-message-edit-error">{{ error }}</p>
      <div class="chat-message-edit-form-actions">
        <button type="button" class="chat-message-edit-btn" @click="cancel">Cancel</button>
        <button type="submit" class="chat-message-edit-btn chat-message-edit-btn--primary" :disabled="!canSave">Save &amp; resubmit</button>
      </div>
    </form>`,
};

export const LinkPreviewCard = {
  props: {
    preview: { type: Object, required: true },
    url: { type: String, default: "" },
  },
  computed: {
    site() {
      return this.preview.site_name || safeHostOf(this.url) || "";
    },
    title() {
      return this.preview.title || this.url;
    },
  },
  template: `
    <a class="link-preview-card" :href="url || null" target="_blank" rel="noopener noreferrer">
      <span class="link-preview-site">{{ site }}</span>
      <span class="link-preview-title">{{ title }}</span>
      <span v-if="preview.description" class="link-preview-desc">{{ preview.description }}</span>
    </a>`,
};

export const DropdownMenu = {
  props: {
    menuId: { type: String, default: "" },
    summary: { type: String, default: "Menu ▾" },
    items: { type: Array, default: () => [] },
    disabled: { type: Boolean, default: false },
  },
  emits: ["select"],
  template: `
    <details :id="menuId || null" ref="root" class="download-menu" :disabled="disabled || null">
      <summary class="download-menu-summary">{{ summary }}</summary>
      <ul class="download-menu-list" role="menu" @click="onPick">
        <li v-for="(it, i) in items" :key="i">
          <button type="button" role="menuitem"
                  :data-format="it.format ?? null" :data-value="it.value ?? null">{{ it.label }}</button>
        </li>
      </ul>
    </details>`,
  mounted() {
    this._outside = (e) => {
      const root = this.$refs.root;
      if (root?.open && !root.contains(e.target)) root.open = false;
    };
    document.addEventListener("click", this._outside);
  },
  beforeUnmount() {
    document.removeEventListener("click", this._outside);
  },
  methods: {
    onPick(e) {
      const btn = e.target.closest("button[data-format], button[data-value]");
      if (!btn) return;
      this.$emit("select", {
        format: btn.dataset.format ?? null,
        value: btn.dataset.value ?? null,
      });
      const root = this.$refs.root;
      if (root) root.open = false;
    },
  },
};

export const PageHeader = {
  props: {
    title: { type: String, required: true },
    subtitle: { type: String, default: "" },
    crumb: { type: String, default: "nagent" },
  },
  template: `
    <header class="tasks-header page-header">
      <div class="tasks-header-text">
        <nav class="page-header-crumb" aria-label="Breadcrumb">{{ crumb }} <span aria-hidden="true">›</span> {{ title }}</nav>
        <h2>{{ title }}</h2>
        <p v-if="$slots.subtitle" class="tasks-sub"><slot name="subtitle"></slot></p>
        <p v-else-if="subtitle" class="tasks-sub">{{ subtitle }}</p>
      </div>
      <div class="tasks-header-actions"><slot name="actions"></slot></div>
    </header>`,
};

export const StatusPill = {
  props: {
    state: { type: String, default: "muted" },
    label: { type: String, default: "" },
  },
  computed: {
    text() {
      return this.label || this.state;
    },
  },
  template: `<span class="status-pill" :data-state="state">{{ text }}</span>`,
};

export const Field = {
  props: {
    label: { type: String, default: "" },
    labelClass: { type: String, default: "" },
    modelValue: { type: [String, Number], default: "" },
    type: { type: String, default: "text" },
    inputId: { type: String, default: "" },
    placeholder: { type: String, default: "" },
    hint: { type: String, default: "" },
    error: { type: String, default: "" },
    rows: { type: [Number, String], default: 2 },
    min: { type: [Number, String], default: undefined },
    max: { type: [Number, String], default: undefined },
    step: { type: [Number, String], default: undefined },
    required: { type: Boolean, default: false },
  },
  emits: ["update:modelValue"],
  template: `
    <label :class="labelClass || null">
      {{ label }}
      <textarea v-if="type === 'textarea'" :id="inputId || null" :rows="rows"
                :placeholder="placeholder || null" :required="required || null"
                :value="modelValue"
                @input="$emit('update:modelValue', $event.target.value)"></textarea>
      <input v-else :id="inputId || null" :type="type" :placeholder="placeholder || null"
             :required="required || null" :min="min" :max="max" :step="step"
             :value="modelValue"
             @input="$emit('update:modelValue', $event.target.value)" />
      <small v-if="hint">{{ hint }}</small>
      <p v-if="error" class="field-error" role="alert">{{ error }}</p>
    </label>`,
};

window.nagentMarkdown = {
  escapeHtml,
  normalizeMathDelimiters,
  sanitizeHtml,
  markdownToHtml,
  decorateSafeLinks,
  renderMathInDom,
};

let dialogApi = null;

const DialogHost = {
  template: `
    <dialog ref="dlg" class="confirm-dialog" @close="onClose" @click="onBackdrop">
      <p class="confirm-dialog-message">{{ st.message }}</p>
      <input v-if="st.mode === 'prompt'" ref="promptInput" class="confirm-dialog-input"
             type="text" autocomplete="off" :spellcheck="false" v-model="st.input"
             @keydown.enter.prevent="accept">
      <div class="confirm-dialog-actions">
        <button type="button" class="ghost" @click="cancel">Cancel</button>
        <button type="button" :class="st.mode === 'prompt' ? 'primary' : 'danger'"
                @click="accept">{{ st.confirmLabel }}</button>
      </div>
    </dialog>`,
  setup() {
    const dlg = ref(null);
    const promptInput = ref(null);
    const st = reactive({
      mode: "confirm",
      message: "",
      confirmLabel: "Confirm",
      input: "",
      ret: "",
      resolve: null,
    });
    function onClose() {
      const r = st.resolve;
      st.resolve = null;
      if (!r) return;
      if (st.mode === "prompt") r(st.ret === "ok" ? st.input : null);
      else r(st.ret === "confirm");
    }
    function onBackdrop(e) {
      if (e.target === dlg.value) cancel();
    }
    function cancel() {
      st.ret = "cancel";
      if (dlg.value && dlg.value.open) dlg.value.close();
    }
    function accept() {
      st.ret = st.mode === "prompt" ? "ok" : "confirm";
      if (dlg.value && dlg.value.open) dlg.value.close();
    }
    function open(opts) {
      st.mode = opts.mode;
      st.message = String(opts.message ?? "");
      st.confirmLabel = opts.confirmLabel || (opts.mode === "prompt" ? "OK" : "Confirm");
      st.input = opts.defaultValue != null ? String(opts.defaultValue) : "";
      st.ret = "";
      return new Promise((resolve) => {
        st.resolve = resolve;
        if (!dlg.value.open) dlg.value.showModal();
        nextTick(() => {
          if (st.mode === "prompt" && promptInput.value) {
            promptInput.value.focus();
            promptInput.value.select();
          }
        });
      });
    }
    dialogApi = { open };
    return { dlg, promptInput, st, onClose, onBackdrop, cancel, accept };
  },
};

function mountDialogHost() {
  const el = document.getElementById("vue-dialog-host");
  if (!el || el.__vue_app__) return;
  const app = createApp(DialogHost);
  app.mount(el);
}

export function nagentConfirm(message, opts = {}) {
  return dialogApi.open({ mode: "confirm", message, confirmLabel: opts.confirmLabel });
}

export function nagentPrompt(message, defaultValue, opts = {}) {
  return dialogApi.open({ mode: "prompt", message, defaultValue, confirmLabel: opts.confirmLabel });
}

const FILTER_THRESHOLD = 8;

function labelOf(select) {
  const opt = select.selectedOptions && select.selectedOptions[0];
  return opt ? opt.textContent : select.value || "";
}

function groupOf(opt) {
  if (opt.dataset && opt.dataset.group) return opt.dataset.group;
  const p = opt.parentNode;
  if (p && p.tagName === "OPTGROUP") return p.label || "";
  return "";
}

function scrollLimits(el) {
  let p = el;
  while (p && p !== document.body) {
    const s = getComputedStyle(p);
    if (/(auto|scroll|clip)/.test(s.overflowY)) return p.getBoundingClientRect();
    p = p.parentElement;
  }
  return { top: 0, bottom: window.innerHeight, left: 0, width: window.innerWidth };
}

let openComboApi = null;

const ComboBox = {
  props: ["select", "options", "host"],
  template: `
    <button ref="btn" type="button" class="combo-btn" aria-haspopup="listbox"
            :aria-expanded="open ? 'true' : 'false'" :disabled="disabled" :title="label"
            @click.stop="onBtn">{{ label }}</button>
    <Teleport to="body">
      <div v-if="open" ref="dropdown" class="combo-dropdown" :style="ddStyle">
        <input v-if="showFilter" ref="filter" type="text" v-model="query"
               :placeholder="filterPlaceholder" autocomplete="off" :spellcheck="false"
               @keydown.enter.prevent="pickFirst" @keydown.esc.stop="closeFocus">
        <ul class="combo-options" role="listbox">
          <template v-for="(g, gi) in grouped" :key="gi">
            <li v-if="g.group" class="combo-group">{{ g.group }}</li>
            <li v-for="o in g.items" :key="o.value" class="combo-option"
                :class="{ 'combo-option--selected': o.value === value }" role="option"
                :data-value="o.value" @click="pick(o.value)">{{ o.label }}</li>
          </template>
        </ul>
      </div>
    </Teleport>`,
  setup(props) {
    const select = props.select;
    const opts = props.options || {};
    const open = ref(false);
    const query = ref("");
    const tick = ref(0);
    const ddStyle = ref({});
    const btn = ref(null);
    const dropdown = ref(null);
    const filter = ref(null);
    let observer = null;

    const disabled = computed(() => { tick.value; return select.disabled; });
    const value = computed(() => { tick.value; return select.value; });
    const label = computed(() => {
      tick.value;
      return labelOf(select) || opts.placeholder || "—";
    });
    const showFilter = computed(() => {
      tick.value;
      return select.options.length > FILTER_THRESHOLD;
    });
    const filterPlaceholder = computed(() => opts.filterPlaceholder || "Filter…");
    const grouped = computed(() => {
      tick.value;
      const q = query.value.trim().toLowerCase();
      const groups = new Map();
      for (const opt of Array.from(select.options)) {
        if (opt.disabled) continue;
        const g = groupOf(opt);
        if (q && !`${opt.textContent} ${g}`.toLowerCase().includes(q)) continue;
        if (!groups.has(g)) groups.set(g, []);
        groups.get(g).push({ value: opt.value, label: opt.textContent });
      }
      return Array.from(groups, ([group, items]) => ({ group, items }));
    });

    function close() {
      open.value = false;
      if (openComboApi === api) openComboApi = null;
    }
    function computeStyle() {
      const limits = scrollLimits(props.host);
      const r = btn.value.getBoundingClientRect();
      const viewRight = limits.width ? limits.left + limits.width : window.innerWidth;
      const spaceAbove = r.top - limits.top;
      const spaceBelow = limits.bottom - r.bottom;
      const openUp = spaceBelow < 200 && spaceAbove > spaceBelow;
      const maxH = Math.max(120, Math.min(352, (openUp ? spaceAbove : spaceBelow) - 8));
      const st = {
        position: "fixed",
        minWidth: "0px",
        maxHeight: `${Math.floor(maxH)}px`,
        maxWidth: `${Math.floor(Math.min(384, limits.width - 8))}px`,
        width: `${Math.floor(Math.max(r.width, 160))}px`,
        left: `${Math.floor(Math.max(limits.left || 0, Math.min(r.left, viewRight - r.width)))}px`,
      };
      if (openUp) {
        st.top = "auto";
        st.bottom = `${Math.floor(window.innerHeight - r.top + 4)}px`;
      } else {
        st.bottom = "auto";
        st.top = `${Math.floor(r.bottom + 4)}px`;
      }
      ddStyle.value = st;
    }
    function doOpen() {
      if (openComboApi && openComboApi !== api) openComboApi.close();
      openComboApi = api;
      query.value = "";
      computeStyle();
      open.value = true;
      nextTick(() => {
        if (showFilter.value && filter.value) filter.value.focus();
      });
    }
    function onBtn(ev) {
      ev.stopPropagation();
      if (select.disabled) return;
      if (open.value) close();
      else doOpen();
    }
    function pick(v) {
      select.value = v;
      tick.value++;
      close();
      select.dispatchEvent(new Event("change", { bubbles: true }));
    }
    function pickFirst() {
      const first = grouped.value[0] && grouped.value[0].items[0];
      if (!first && grouped.value.length) {
        const g = grouped.value.find((g) => g.items.length);
        if (g) pick(g.items[0].value);
        return;
      }
      if (first) pick(first.value);
    }
    function closeFocus() {
      close();
      btn.value?.focus();
    }
    function onDocClick(ev) {
      if (!open.value) return;
      const t = ev.target;
      if (props.host.contains(t)) return;
      if (dropdown.value && dropdown.value.contains(t)) return;
      close();
    }
    function onDocKey(ev) {
      if (ev.key === "Escape" && open.value) closeFocus();
    }
    function onScroll(ev) {
      if (!open.value) return;
      if (dropdown.value && dropdown.value.contains(ev.target)) return;
      close();
    }
    function onResize() {
      if (open.value) close();
    }
    function onSelectChange() {
      tick.value++;
    }

    onMounted(() => {
      if (typeof MutationObserver === "function") {
        observer = new MutationObserver(() => { tick.value++; });
        observer.observe(select, {
          childList: true,
          subtree: true,
          attributes: true,
          attributeFilter: ["disabled"],
        });
      }
      select.addEventListener("change", onSelectChange);
      document.addEventListener("click", onDocClick);
      document.addEventListener("keydown", onDocKey);
      window.addEventListener("scroll", onScroll, true);
      window.addEventListener("resize", onResize);
    });
    onUnmounted(() => {
      observer?.disconnect();
      select.removeEventListener("change", onSelectChange);
      document.removeEventListener("click", onDocClick);
      document.removeEventListener("keydown", onDocKey);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
      if (openComboApi === api) openComboApi = null;
    });

    const api = {
      select,
      wrap: props.host,
      refresh() { tick.value++; },
      close,
    };
    select.__comboApi = api;
    return {
      open, query, ddStyle, btn, dropdown, filter,
      disabled, value, label, showFilter, filterPlaceholder, grouped,
      onBtn, pick, pickFirst, close, closeFocus,
    };
  },
};

export function mountCombo(select, opts = {}) {
  if (!select || select.tagName !== "SELECT") return null;
  if (select.dataset.comboEnhanced) return select.__comboApi || null;
  if (select.id === "chat-model" || select.hasAttribute("data-combo-skip")) return null;
  const wrap = document.createElement("span");
  wrap.className = "combo";
  const host = document.createElement("span");
  if (select.parentNode) select.parentNode.insertBefore(wrap, select);
  wrap.appendChild(host);
  wrap.appendChild(select);
  select.dataset.comboEnhanced = "1";
  select.hidden = true;
  const app = createApp(ComboBox, { select, options: opts, host: wrap });
  app.mount(host);
  return select.__comboApi || null;
}

export function enhanceAll(root) {
  const scope = root || document;
  for (const sel of scope.querySelectorAll("select")) {
    mountCombo(sel, { filter: true });
  }
}

export function mountToolEntry(el, entry) {
  if (!el) return null;
  const state = reactive({ entry: { ...entry } });
  const app = createApp({
    setup: () => () => h(ToolEntry, { entry: state.entry }),
  });
  app.mount(el);
  return {
    el,
    update(patch) {
      Object.assign(state.entry, patch);
    },
    unmount() {
      app.unmount();
    },
  };
}

export function mountToolCard(el, card) {
  if (!el) return null;
  const state = reactive({ card: { ...card } });
  const app = createApp({
    setup: () => () => h(ToolCard, { card: state.card }),
  });
  app.mount(el);
  return {
    el,
    update(patch) {
      Object.assign(state.card, patch);
    },
    unmount() {
      app.unmount();
    },
  };
}

mountDialogHost();

window.nagentConfirm = nagentConfirm;
window.nagentPrompt = nagentPrompt;
window.nagentCombo = { enhance: mountCombo, enhanceAll };

function boot() { enhanceAll(document); }
if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
else boot();
window.addEventListener("app-shell-mounted", boot);
