import { reactive } from "/static/vendor/vue/vue.esm-browser.prod.js";
import { store, chatRuntime } from "/static/store.js";
import {
  applyOutboxEdit,
  beginOutboxEdit,
  cancelOutboxEdit,
  isEditing,
} from "./outbox-core.js";

export const outbox = reactive({ items: [] });

const IDLE_POLL_MS = 120;

let seq = 0;
let draining = false;
let drainDeps = {
  send: () => {},
};

export function initOutbox(deps) {
  drainDeps = { ...drainDeps, ...deps };
}

function turnInFlight() {
  return chatRuntime.inflight !== null || store.chat.paused;
}

async function waitForIdle() {
  while (turnInFlight() || isEditing(outbox.items)) {
    await new Promise((r) => setTimeout(r, IDLE_POLL_MS));
  }
}

export function enqueueMessage(text, id) {
  const trimmed = String(text || "").trim();
  if (!trimmed) return null;
  const item = { id: id || `outbox-${(seq += 1)}`, text: trimmed };
  outbox.items.push(item);
  void drainOutbox();
  return item;
}

export function removeFromOutbox(id) {
  const index = outbox.items.findIndex((i) => i.id === id);
  if (index >= 0) outbox.items.splice(index, 1);
}

export function startEdit(id) {
  return beginOutboxEdit(outbox.items, id);
}

export function cancelEdit(id) {
  return cancelOutboxEdit(outbox.items, id);
}

export function saveEdit(id, text) {
  return applyOutboxEdit(outbox.items, id, text);
}

async function drainOutbox() {
  if (draining) return;
  draining = true;
  try {
    while (outbox.items.length > 0) {
      await waitForIdle();
      const next = outbox.items.shift();
      if (!next) return;
      await drainDeps.send(next.text);
    }
  } finally {
    draining = false;
  }
}
