export function validateOutboxText(text) {
  const trimmed = String(text || "").trim();
  return trimmed || null;
}

export function findOutboxItem(items, id) {
  return items.find((i) => i.id === id) || null;
}

export function isEditing(items) {
  return items.some((i) => i.editing);
}

export function beginOutboxEdit(items, id) {
  const item = findOutboxItem(items, id);
  if (!item) return false;
  item.editing = true;
  return true;
}

export function cancelOutboxEdit(items, id) {
  const item = findOutboxItem(items, id);
  if (!item) return false;
  item.editing = false;
  return true;
}

export function applyOutboxEdit(items, id, text) {
  const index = items.findIndex((i) => i.id === id);
  if (index < 0) return "race";
  const trimmed = validateOutboxText(text);
  if (!trimmed) return "invalid";
  items[index].text = trimmed;
  items[index].editing = false;
  return "saved";
}