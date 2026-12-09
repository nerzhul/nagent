export function preselectFromBrowser(selectEl) {
  if (!selectEl || typeof HTMLSelectElement === "undefined"
      || !(selectEl instanceof HTMLSelectElement)) {
    return null;
  }
  if (selectEl.value) return null;

  const tags = [];
  if (Array.isArray(navigator.languages)) {
    for (const l of navigator.languages) {
      if (l) tags.push(l);
    }
  }
  if (navigator.language && !tags.includes(navigator.language)) {
    tags.push(navigator.language);
  }
  if (tags.length === 0) return null;

  const supported = new Set();
  for (const opt of selectEl.options) {
    if (opt.value) supported.add(opt.value.toLowerCase());
  }

  for (const tag of tags) {
    const primary = String(tag).split(/[-_]/)[0].toLowerCase();
    if (primary && supported.has(primary)) {
      selectEl.value = primary;
      selectEl.dispatchEvent(new Event("change", { bubbles: true }));
      return primary;
    }
  }
  return null;
}
