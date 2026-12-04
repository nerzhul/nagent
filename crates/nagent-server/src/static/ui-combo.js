(function () {
  "use strict";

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

  function enhance(select, opts) {
    if (!select || select.tagName !== "SELECT") return null;
    if (select.dataset.comboEnhanced) return select.__comboApi || null;
    if (select.id === "chat-model" || select.hasAttribute("data-combo-skip")) return null;
    opts = opts || {};
    select.dataset.comboEnhanced = "1";
    select.hidden = true;

    const wrap = document.createElement("span");
    wrap.className = "combo";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "combo-btn";
    btn.setAttribute("aria-haspopup", "listbox");
    btn.setAttribute("aria-expanded", "false");
    const dropdown = document.createElement("div");
    dropdown.className = "combo-dropdown";
    dropdown.hidden = true;
    let filterInput = null;
    if (opts.filter) {
      filterInput = document.createElement("input");
      filterInput.type = "text";
      filterInput.placeholder = opts.filterPlaceholder || "Filter…";
      filterInput.autocomplete = "off";
      filterInput.spellcheck = false;
      dropdown.appendChild(filterInput);
    }
    const list = document.createElement("ul");
    list.className = "combo-options";
    list.setAttribute("role", "listbox");
    dropdown.appendChild(list);
    if (select.parentNode) select.parentNode.insertBefore(wrap, select);
    wrap.appendChild(btn);
    wrap.appendChild(select);
    wrap.appendChild(dropdown);

    function syncButton() {
      btn.textContent = labelOf(select) || opts.placeholder || "—";
      btn.disabled = select.disabled;
      btn.title = labelOf(select);
    }

    function buildList() {
      list.textContent = "";
      const many = select.options.length > FILTER_THRESHOLD;
      if (filterInput) filterInput.hidden = !many;
      const q = filterInput && many ? filterInput.value.trim().toLowerCase() : "";
      const groups = new Map();
      for (const opt of Array.from(select.options)) {
        if (opt.disabled) continue;
        const g = groupOf(opt);
        if (q && !`${opt.textContent} ${g}`.toLowerCase().includes(q)) continue;
        if (!groups.has(g)) groups.set(g, []);
        groups.get(g).push(opt);
      }
      for (const [g, items] of groups) {
        if (g) {
          const gh = document.createElement("li");
          gh.className = "combo-group";
          gh.textContent = g;
          list.appendChild(gh);
        }
        for (const opt of items) {
          const item = document.createElement("li");
          item.className = "combo-option" + (opt.value === select.value ? " combo-option--selected" : "");
          item.textContent = opt.textContent;
          item.setAttribute("role", "option");
          item.dataset.value = opt.value;
          list.appendChild(item);
        }
      }
    }

    function close() {
      dropdown.hidden = true;
      btn.setAttribute("aria-expanded", "false");
    }

    function scrollLimits() {
      let p = wrap.parentElement;
      while (p && p !== document.body) {
        const st = getComputedStyle(p);
        if (/(auto|scroll|clip)/.test(st.overflowY)) return p.getBoundingClientRect();
        p = p.parentElement;
      }
      return { top: 0, bottom: window.innerHeight, left: 0, width: window.innerWidth };
    }

    function open() {
      syncButton();
      buildList();
      for (const d of document.querySelectorAll(".combo-dropdown")) {
        if (d.__comboSelect && !d.__comboSelect.isConnected) d.remove();
      }
      dropdown.__comboSelect = select;
      if (dropdown.parentNode !== document.body) document.body.appendChild(dropdown);
      const r = btn.getBoundingClientRect();
      const limits = scrollLimits();
      const viewRight = limits.width ? limits.left + limits.width : window.innerWidth;
      const spaceAbove = r.top - limits.top;
      const spaceBelow = limits.bottom - r.bottom;
      const openUp = spaceBelow < 200 && spaceAbove > spaceBelow;
      const maxH = Math.max(120, Math.min(352, (openUp ? spaceAbove : spaceBelow) - 8));
      dropdown.style.position = "fixed";
      dropdown.style.minWidth = "0px";
      dropdown.style.maxHeight = `${Math.floor(maxH)}px`;
      dropdown.style.maxWidth = `${Math.floor(Math.min(384, limits.width - 8))}px`;
      dropdown.style.width = `${Math.floor(Math.max(r.width, 160))}px`;
      dropdown.style.left = `${Math.floor(Math.max(limits.left || 0, Math.min(r.left, viewRight - r.width)))}px`;
      if (openUp) {
        dropdown.style.top = "auto";
        dropdown.style.bottom = `${Math.floor(window.innerHeight - r.top + 4)}px`;
      } else {
        dropdown.style.bottom = "auto";
        dropdown.style.top = `${Math.floor(r.bottom + 4)}px`;
      }
      dropdown.hidden = false;
      btn.setAttribute("aria-expanded", "true");
      if (filterInput && select.options.length > FILTER_THRESHOLD && !filterInput.hidden) {
        filterInput.value = "";
        buildList();
        filterInput.focus();
      }
    }

    btn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      if (select.disabled) return;
      if (dropdown.hidden) open(); else close();
    });
    document.addEventListener("click", (ev) => {
      if (!dropdown.hidden && !wrap.contains(ev.target) && !dropdown.contains(ev.target)) close();
    });
    document.addEventListener("keydown", (ev) => {
      if (ev.key === "Escape" && !dropdown.hidden) { close(); btn.focus(); }
    });
    window.addEventListener("scroll", (ev) => {
      if (!dropdown.hidden && ev.target !== list && !dropdown.contains(ev.target)) close();
    }, true);
    window.addEventListener("resize", () => { if (!dropdown.hidden) close(); });
    list.addEventListener("click", (ev) => {
      const item = ev.target && ev.target.closest ? ev.target.closest("li.combo-option") : null;
      if (!item) return;
      select.value = item.dataset.value;
      syncButton();
      close();
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    if (filterInput) {
      filterInput.addEventListener("input", buildList);
      filterInput.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") {
          const first = list.querySelector("li.combo-option");
          if (first) { ev.preventDefault(); first.click(); }
        }
      });
    }
    select.addEventListener("change", syncButton);
    if (typeof MutationObserver === "function") {
      new MutationObserver(() => syncButton()).observe(select, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ["disabled"],
      });
    }
    syncButton();

    const api = {
      select,
      wrap,
      refresh() { syncButton(); if (!dropdown.hidden) buildList(); },
      close,
    };
    select.__comboApi = api;
    return api;
  }

  function enhanceAll(root) {
    const scope = root || document;
    for (const sel of scope.querySelectorAll("select")) {
      if (sel.dataset.comboEnhanced || sel.id === "chat-model" || sel.hasAttribute("data-combo-skip")) continue;
      enhance(sel, { filter: true });
    }
  }

  function boot() { enhanceAll(document); }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
  else boot();
  window.addEventListener("app-shell-mounted", boot);

  globalThis.nagentCombo = { enhance, enhanceAll };
})();
