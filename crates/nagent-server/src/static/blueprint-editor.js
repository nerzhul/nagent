(function () {
  "use strict";

  const NODE_W = 190;
  const TITLE_H = 40;
  const PORT_H = 22;
  const META_PATH = "/api/blueprints/meta/node-types";
  const BASE_PATH = "/api/blueprints";

  // Lazy getters: blueprint-editor-view.js mounts Vue islands on
  // `#bp-palette` / `#bp-editor-status` / `#bp-editor-title`, which
  // replaces those nodes after this classic script runs — a top-level
  // capture would hold detached elements.
  const els = {
    get status() { return document.getElementById("bp-editor-status"); },
    get title() { return document.getElementById("bp-editor-title"); },
    get select() { return document.getElementById("bp-select"); },
    get palette() { return document.getElementById("bp-palette"); },
    get canvasWrap() { return document.getElementById("bp-canvas-wrap"); },
    get canvas() { return document.getElementById("bp-canvas"); },
    get inspector() { return document.getElementById("bp-inspector"); },
    get saveBtn() { return document.getElementById("bp-save-btn"); },
    get runBtn() { return document.getElementById("bp-run-btn"); },
    get dupBtn() { return document.getElementById("bp-dup-btn"); },
    get delBtn() { return document.getElementById("bp-del-btn"); },
    get runsBtn() { return document.getElementById("bp-runs-btn"); },
  };

  let bp = null;
  let descriptors = {};
  let selectedNodeId = null;
  let selectedEdgeId = null;
  let view = { x: 30, y: 30, k: 1 };
  let drag = null;
  let dirty = false;
  let errorMarks = { nodes: new Set(), edges: new Set() };
  let idCounter = 1;
  let changeListeners = [];

  const SVGNS = "http://www.w3.org/2000/svg";

  function csrfHeaders() {
    return window.nagentAuth?.csrfHeaders?.() || {};
  }

  async function apiFetch(path, options) {
    const resp = await fetch(path, {
      credentials: "same-origin",
      ...(options || {}),
      headers: { ...(csrfHeaders() || {}), ...((options || {}).headers || {}) },
    });
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      try {
        const body = await resp.json();
        if (body && typeof body.error === "string") msg = body.error;
      } catch (_e) { /* keep the status */ }
      const err = new Error(msg);
      err.status = resp.status;
      throw err;
    }
    if (resp.status === 204) return null;
    const text = await resp.text();
    return text ? JSON.parse(text) : null;
  }

  function setStatus(message, state) {
    const hook = window.__nagentBpEditorView;
    if (hook) {
      hook.setStatus(message || "", state || "");
      return;
    }
    if (!els.status) return;
    els.status.textContent = message || "";
    els.status.dataset.state = state || "";
  }

  function setTitle(t) {
    const hook = window.__nagentBpEditorView;
    if (hook) {
      hook.setTitle(t);
      return;
    }
    if (els.title) els.title.textContent = t;
  }

  function svgEl(tag, attrs, parent) {
    const el = document.createElementNS(SVGNS, tag);
    for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, String(v));
    if (parent) parent.appendChild(el);
    return el;
  }

  function fitText(s, maxW, charW) {
    s = String(s || "");
    if (s.length * charW <= maxW) return s;
    const n = Math.max(1, Math.floor(maxW / charW) - 1);
    return s.slice(0, n) + "…";
  }

  function desc(type) {
    return descriptors[type] || null;
  }

  function nodeById(id) {
    return (bp.graph.nodes || []).find((n) => n.id === id) || null;
  }

  function edgeById(id) {
    return (bp.graph.edges || []).find((e) => e.id === id) || null;
  }

  function incomingEdges(nodeId) {
    return (bp.graph.edges || []).filter((e) => e.to === nodeId);
  }

  function outgoingEdges(nodeId) {
    return (bp.graph.edges || []).filter((e) => e.from === nodeId);
  }

  function inputPortsOf(node) {
    const d = desc(node.type);
    if (!d) return [];
    if (d.category === "llm") {
      const used = incomingEdges(node.id).map((e) => e.to_port);
      if (used.length === 0) return ["input"];
      return used;
    }
    return d.input_ports || [];
  }

  function nodeHeight(node) {
    const rows = Math.max(inputPortsOf(node).length, desc(node.type)?.has_output ? 1 : 0);
    return TITLE_H + Math.max(rows, 1) * PORT_H + 6;
  }

  function uniqueId(prefix) {
    let id;
    do {
      id = `${prefix}${idCounter++}`;
    } while (nodeById(id) || edgeById(id));
    return id;
  }

  function ensureConfig(node) {
    if (!node.config || typeof node.config !== "object") node.config = {};
    return node.config;
  }

  function defaultConfig(type) {
    switch (type) {
      case "input.text": return { text: "" };
      case "input.github_pr": return { repo: "", number: "latest", mode: "detail", account: "default" };
      case "input.shortcut_story": return { mode: "detail", id: "", query: "", limit: 10 };
      case "llm.prompt": return { model: "", system: "", template: "{{input}}", temperature: "", max_tokens: "", on_error: "stop" };
      case "output.text": return { format: "markdown" };
      default: return {};
    }
  }

  const CATEGORY_ORDER = { input: 0, llm: 1, output: 2 };
  const X_GAP = 90;
  const Y_GAP = 28;

  function smartPosition(type) {
    const nodes = (bp && bp.graph.nodes) || [];
    const sel = selectedNodeId ? nodeById(selectedNodeId) : null;
    const d = desc(type);
    if (sel && d) {
      if (sel.type === type) {
        return { x: sel.position.x, y: sel.position.y + nodeHeight(sel) + Y_GAP };
      }
      const sd = desc(sel.type);
      if (sd && CATEGORY_ORDER[d.category] === CATEGORY_ORDER[sd.category] + 1) {
        const same = nodes.filter((n) => n.type === type);
        if (same.length) {
          const last = same[same.length - 1];
          return { x: last.position.x, y: last.position.y + nodeHeight(last) + Y_GAP };
        }
        return { x: sel.position.x + NODE_W + X_GAP, y: sel.position.y };
      }
    }
    const rect = els.canvas.getBoundingClientRect();
    return {
      x: (rect.width / 2 - view.x) / view.k - NODE_W / 2,
      y: (rect.height / 2 - view.y) / view.k - TITLE_H / 2,
    };
  }

  function addNode(type, at) {
    const d = desc(type);
    if (!d || !bp) return;
    const node = {
      id: uniqueId("n"),
      type,
      name: d.type_id,
      position: { x: at.x, y: at.y },
      config: defaultConfig(type),
    };
    bp.graph.nodes.push(node);
    markDirty();
    renderAll();
    selectNode(node.id);
  }

  function removeNode(id) {
    if (!bp) return;
    bp.graph.edges = (bp.graph.edges || []).filter((e) => e.from !== id && e.to !== id);
    bp.graph.nodes = (bp.graph.nodes || []).filter((n) => n.id !== id);
    if (selectedNodeId === id) selectedNodeId = null;
    markDirty();
    renderAll();
  }

  function removeEdge(id) {
    if (!bp) return;
    bp.graph.edges = (bp.graph.edges || []).filter((e) => e.id !== id);
    if (selectedEdgeId === id) selectedEdgeId = null;
    markDirty();
    renderAll();
  }

  function portNameForTarget(targetNode, sourceNode) {
    const d = desc(targetNode.type);
    if (d && d.category === "llm") {
      const base = (sourceNode.name || sourceNode.id || "input").trim() || "input";
      return base.replace(/[^a-z0-9-_]/gi, "_").toLowerCase().slice(0, 40) || "input";
    }
    return (d.input_ports || [])[0] || "in";
  }

  function addEdge(fromId, toId, toPort) {
    if (!bp || fromId === toId) return;
    const from = nodeById(fromId);
    const to = nodeById(toId);
    if (!from || !to) return;
    const fd = desc(from.type);
    if (!fd || !fd.has_output) return;
    bp.graph.edges = (bp.graph.edges || []).filter((e) => !(e.to === toId && e.to_port === toPort));
    bp.graph.edges.push({ id: uniqueId("e"), from: fromId, from_port: "out", to: toId, to_port: toPort });
    markDirty();
    renderAll();
  }

  function markDirty() {
    dirty = true;
    setTitle(`${bp.name} *`);
    for (const cb of changeListeners) { try { cb(); } catch (_e) { /* listener error */ } }
  }

  function markClean() {
    dirty = false;
    setTitle(bp.name);
  }

  function canvasPoint(evt) {
    const rect = els.canvas.getBoundingClientRect();
    return {
      x: (evt.clientX - rect.left - view.x) / view.k,
      y: (evt.clientY - rect.top - view.y) / view.k,
    };
  }

  function pinPos(node, port, isOutput) {
    const h = nodeHeight(node);
    if (isOutput) {
      return { x: node.position.x + NODE_W, y: node.position.y + TITLE_H + PORT_H / 2 };
    }
    const ports = inputPortsOf(node);
    const idx = Math.max(0, ports.indexOf(port));
    return { x: node.position.x, y: node.position.y + TITLE_H + idx * PORT_H + PORT_H / 2 };
  }

  function edgePath(e) {
    const from = nodeById(e.from);
    const to = nodeById(e.to);
    if (!from || !to) return "";
    const a = pinPos(from, e.from_port, true);
    const b = pinPos(to, e.to_port, false);
    const dx = Math.max(40, Math.abs(b.x - a.x) / 2);
    return `M ${a.x} ${a.y} C ${a.x + dx} ${a.y}, ${b.x - dx} ${b.y}, ${b.x} ${b.y}`;
  }

  function applyView() {
    const vp = els.canvas.querySelector("#bp-viewport");
    if (vp) vp.setAttribute("transform", `translate(${view.x} ${view.y}) scale(${view.k})`);
  }

  function renderAll() {
    renderCanvas();
    renderInspector();
  }

  function renderCanvas() {
    if (!els.canvas || !bp) return;
    els.canvas.textContent = "";
    const defs = svgEl("defs", {}, els.canvas);
    const pattern = svgEl("pattern", { id: "bp-grid", width: 24, height: 24, patternUnits: "userSpaceOnUse" }, defs);
    svgEl("path", { d: "M 24 0 L 0 0 0 24", fill: "none", stroke: "var(--bp-grid, #2a2f3a)", "stroke-width": 1 }, pattern);
    const vp = svgEl("g", { id: "bp-viewport" }, els.canvas);
    svgEl("rect", { x: -100000, y: -100000, width: 200000, height: 200000, fill: "url(#bp-grid)", class: "bp-bg" }, vp);

    const edgesG = svgEl("g", { class: "bp-edges" }, vp);
    for (const e of bp.graph.edges || []) {
      const p = svgEl("path", {
        d: edgePath(e),
        class: "bp-edge" + (selectedEdgeId === e.id ? " selected" : ""),
        "data-edge": e.id,
      }, edgesG);
      p.addEventListener("pointerdown", (ev) => {
        ev.stopPropagation();
        selectedEdgeId = e.id;
        selectedNodeId = null;
        renderAll();
      });
    }

    const nodesG = svgEl("g", { class: "bp-nodes" }, vp);
    for (const node of bp.graph.nodes || []) {
      const g = svgEl("g", {
        class: "bp-node" + (selectedNodeId === node.id ? " selected" : "") + (errorMarks.nodes.has(node.id) ? " error" : ""),
        transform: `translate(${node.position.x} ${node.position.y})`,
        "data-node": node.id,
      }, nodesG);
      const h = nodeHeight(node);
      svgEl("rect", { x: 0, y: 0, width: NODE_W, height: h, rx: 8, class: "bp-node-box" }, g);
      const title = svgEl("text", { x: 10, y: 15, class: "bp-node-title" }, g);
      title.textContent = fitText(node.name || node.type, NODE_W - 20, 6.4);
      const typeText = svgEl("text", { x: 10, y: 29, class: "bp-node-type" }, g);
      typeText.textContent = fitText(node.type, NODE_W - 20, 5.8);
      const ports = inputPortsOf(node);
      ports.forEach((port, i) => {
        const cy = TITLE_H + i * PORT_H + PORT_H / 2;
        const pin = svgEl("circle", { cx: 0, cy, r: 6, class: "bp-pin bp-pin-in", "data-node": node.id, "data-port": port }, g);
        pin.addEventListener("pointerdown", (ev) => {
          ev.stopPropagation();
          startEdgeDrag(ev, node.id, port);
        });
        const lbl = svgEl("text", { x: 12, y: cy + 4, class: "bp-port-label" }, g);
        lbl.textContent = port;
      });
      const d = desc(node.type);
      if (d && d.has_output) {
        const cy = TITLE_H + PORT_H / 2;
        const pin = svgEl("circle", { cx: NODE_W, cy, r: 6, class: "bp-pin bp-pin-out", "data-node": node.id, "data-port": "out" }, g);
        pin.addEventListener("pointerdown", (ev) => {
          ev.stopPropagation();
          startEdgeDrag(ev, node.id, null);
        });
        const lbl = svgEl("text", { x: NODE_W - 12, y: cy + 4, class: "bp-port-label out", "text-anchor": "end" }, g);
        lbl.textContent = "out";
      }
      const status = svgEl("text", { x: 10, y: h - 8, class: "bp-node-status" }, g);
      status.textContent = node.__runStatusText || "";
      g.addEventListener("pointerdown", (ev) => {
        if (ev.target.classList.contains("bp-pin")) return;
        ev.stopPropagation();
        selectedNodeId = node.id;
        selectedEdgeId = null;
        startNodeDrag(ev, node);
        renderAll();
      });
    }
    applyView();
  }

  function startNodeDrag(ev, node) {
    const start = canvasPoint(ev);
    const orig = { x: node.position.x, y: node.position.y };
    drag = {
      kind: "node",
      node,
      dx: orig.x - start.x,
      dy: orig.y - start.y,
    };
    els.canvas.setPointerCapture(ev.pointerId);
  }

  let pendingEdge = null;

  function startEdgeDrag(ev, fromNodeId, toPort) {
    const from = nodeById(fromNodeId);
    if (!from) return;
    const d = desc(from.type);
    if (toPort === null && d && d.has_output) {
      const a = pinPos(from, "out", true);
      pendingEdge = { fromId: fromNodeId, path: svgEl("path", { class: "bp-edge pending" }, els.canvas.querySelector("#bp-viewport")) };
      updatePendingEdge(a);
      drag = { kind: "edge", fromId: fromNodeId };
      els.canvas.setPointerCapture(ev.pointerId);
    } else if (toPort !== null) {
      drag = { kind: "edge", fromId: null, toId: fromNodeId, toPort };
      els.canvas.setPointerCapture(ev.pointerId);
    }
  }

  function updatePendingEdge(fromPos) {
    if (!pendingEdge || !pendingEdge.path) return;
    const rect = els.canvas.getBoundingClientRect();
    const mx = lastMouse ? lastMouse.x - rect.left : fromPos.x * view.k + view.x;
    const my = lastMouse ? lastMouse.y - rect.top : fromPos.y * view.k + view.y;
    const p = { x: (mx - view.x) / view.k, y: (my - view.y) / view.k };
    const dx = Math.max(40, Math.abs(p.x - fromPos.x) / 2);
    pendingEdge.path.setAttribute("d", `M ${fromPos.x} ${fromPos.y} C ${fromPos.x + dx} ${fromPos.y}, ${p.x - dx} ${p.y}, ${p.x} ${p.y}`);
  }

  let lastMouse = null;

  function onPointerMove(ev) {
    lastMouse = { x: ev.clientX, y: ev.clientY };
    if (!drag) return;
    if (drag.kind === "pan") {
      view.x = drag.startViewX + (ev.clientX - drag.startX);
      view.y = drag.startViewY + (ev.clientY - drag.startY);
      applyView();
    } else if (drag.kind === "node") {
      const p = canvasPoint(ev);
      drag.node.position.x = Math.round(p.x + drag.dx);
      drag.node.position.y = Math.round(p.y + drag.dy);
      const g = els.canvas.querySelector(`g.bp-node[data-node="${drag.node.id}"]`);
      if (g) g.setAttribute("transform", `translate(${drag.node.position.x} ${drag.node.position.y})`);
      for (const e of bp.graph.edges || []) {
        const path = els.canvas.querySelector(`path.bp-edge[data-edge="${e.id}"]`);
        if (path) path.setAttribute("d", edgePath(e));
      }
      if (pendingEdge) updatePendingEdge(pinPos(drag.node, "out", true));
    } else if (drag.kind === "edge" && pendingEdge) {
      const from = nodeById(drag.fromId);
      if (from) updatePendingEdge(pinPos(from, "out", true));
    }
  }

  function onPointerUp(ev) {
    if (!drag) return;
    if (drag.kind === "edge") {
      const el = document.elementFromPoint(ev.clientX, ev.clientY);
      const pin = el && el.classList && el.classList.contains("bp-pin") ? el : null;
      if (pendingEdge && pin && pin.classList.contains("bp-pin-in")) {
        const toId = pin.getAttribute("data-node");
        const port = pin.getAttribute("data-port");
        addEdge(drag.fromId, toId, portNameForTarget(nodeById(toId), nodeById(drag.fromId)) || port);
      } else if (drag.fromId === null && drag.toId && pin && pin.classList.contains("bp-pin-out")) {
        addEdge(pin.getAttribute("data-node"), drag.toId, portNameForTarget(nodeById(drag.toId), nodeById(pin.getAttribute("data-node"))) || drag.toPort);
      }
      if (pendingEdge && pendingEdge.path) pendingEdge.path.remove();
      pendingEdge = null;
    } else if (drag.kind === "node") {
      markDirty();
      renderInspector();
    }
    drag = null;
    try { els.canvas.releasePointerCapture(ev.pointerId); } catch (_e) { /* already released */ }
  }

  function onWheel(ev) {
    if (!els.canvas) return;
    ev.preventDefault();
    const rect = els.canvas.getBoundingClientRect();
    const mx = ev.clientX - rect.left;
    const my = ev.clientY - rect.top;
    const factor = Math.exp(-ev.deltaY * 0.0012);
    const k2 = Math.min(2.5, Math.max(0.25, view.k * factor));
    view.x = mx - ((mx - view.x) / view.k) * k2;
    view.y = my - ((my - view.y) / view.k) * k2;
    view.k = k2;
    applyView();
  }

  function onCanvasPointerDown(ev) {
    if (ev.target === els.canvas || ev.target.classList.contains("bp-bg")) {
      selectedNodeId = null;
      selectedEdgeId = null;
      drag = { kind: "pan", startX: ev.clientX, startY: ev.clientY, startViewX: view.x, startViewY: view.y };
      els.canvas.setPointerCapture(ev.pointerId);
      renderAll();
    }
  }

  function onKeyDown(ev) {
    if (ev.key !== "Delete" && ev.key !== "Backspace") return;
    const active = document.activeElement;
    if (active && (active.tagName === "INPUT" || active.tagName === "TEXTAREA" || active.tagName === "SELECT")) return;
    if (selectedNodeId) { removeNode(selectedNodeId); ev.preventDefault(); }
    else if (selectedEdgeId) { removeEdge(selectedEdgeId); ev.preventDefault(); }
  }

  function selectNode(id) {
    selectedNodeId = id;
    selectedEdgeId = null;
    renderAll();
  }

  function modelOptions() {
    const feats = window.__nagentFeatures || {};
    const groups = Array.isArray(feats.llm_model_groups) && feats.llm_model_groups.length > 0
      ? feats.llm_model_groups
      : [{ provider: "internal", label: "Internal", models: (feats.llm_models || []).map((id) => ({ id, full_id: `internal/${id}` })) }];
    const out = [];
    for (const g of groups) {
      for (const m of g.models || []) {
        out.push({ value: m.full_id || `${g.provider}/${m.id}`, label: `${m.full_id || m.id}` });
      }
    }
    return out;
  }

  function field(labelText, input) {
    const label = document.createElement("label");
    label.className = "tasks-field bp-inspector-field";
    const span = document.createElement("span");
    span.textContent = labelText;
    label.appendChild(span);
    label.appendChild(input);
    if (input.tagName === "SELECT" && window.nagentCombo) {
      window.nagentCombo.enhance(input, { filter: true });
    }
    return label;
  }

  function textInput(value, onChange, placeholder) {
    const input = document.createElement("input");
    input.type = "text";
    input.value = value == null ? "" : String(value);
    if (placeholder) input.placeholder = placeholder;
    input.autocomplete = "off";
    input.addEventListener("input", () => onChange(input.value));
    return input;
  }

  function textArea(value, onChange, rows) {
    const ta = document.createElement("textarea");
    ta.rows = rows || 4;
    ta.value = value == null ? "" : String(value);
    ta.addEventListener("input", () => onChange(ta.value));
    return ta;
  }

  function selectInput(value, options, onChange) {
    const sel = document.createElement("select");
    for (const opt of options) {
      const o = document.createElement("option");
      o.value = opt.value;
      o.textContent = opt.label;
      sel.appendChild(o);
    }
    sel.value = value;
    sel.addEventListener("change", () => onChange(sel.value));
    return sel;
  }

  function accountSelect(value, onChange) {
    const sel = document.createElement("select");
    const def = document.createElement("option");
    def.value = "default";
    def.textContent = "default";
    sel.appendChild(def);
    sel.value = value || "default";
    sel.addEventListener("change", () => onChange(sel.value));
    apiFetch("/api/integrations/github/accounts")
      .then((body) => {
        const accounts = (body && body.accounts) || [];
        for (const acc of accounts) {
          const o = document.createElement("option");
          o.value = acc.name;
          o.textContent = acc.is_default ? `${acc.name} (default)` : acc.name;
          sel.appendChild(o);
        }
        if (value && accounts.some((a) => a.name === value)) sel.value = value;
        if (sel.__comboApi) sel.__comboApi.refresh();
      })
      .catch(() => {});
    return sel;
  }

  function numberInput(value, onChange, placeholder) {
    const input = document.createElement("input");
    input.type = "number";
    input.step = "any";
    input.value = value == null || value === "" ? "" : String(value);
    if (placeholder) input.placeholder = placeholder;
    input.addEventListener("input", () => {
      const v = input.value.trim();
      onChange(v === "" ? "" : Number(v));
    });
    return input;
  }

  function renderInspector() {
    if (!els.inspector) return;
    els.inspector.textContent = "";
    const node = selectedNodeId ? nodeById(selectedNodeId) : null;
    if (!node || !bp) {
      const p = document.createElement("p");
      p.className = "bp-inspector-empty";
      p.textContent = bp ? "Select a node to edit its configuration." : "";
      els.inspector.appendChild(p);
      return;
    }
    const cfg = ensureConfig(node);
    const d = desc(node.type);

    const h = document.createElement("h3");
    h.textContent = node.type;
    els.inspector.appendChild(h);

    els.inspector.appendChild(field("Name", textInput(node.name, (v) => { node.name = v; markDirty(); renderCanvas(); })));

    if (node.type === "input.text") {
      els.inspector.appendChild(field("Text (default; overridable per run)", textArea(cfg.text, (v) => { cfg.text = v; markDirty(); }, 5)));
    } else if (node.type === "input.github_pr") {
      els.inspector.appendChild(field("Repo (owner/repo)", textInput(cfg.repo, (v) => { cfg.repo = v; markDirty(); }, "owner/repo")));
      els.inspector.appendChild(field("PR number (or \"latest\")", textInput(cfg.number, (v) => { cfg.number = v; markDirty(); }, "42 or latest")));
      els.inspector.appendChild(field("Account", accountSelect(cfg.account, (v) => { cfg.account = v; markDirty(); })));
      els.inspector.appendChild(field("Mode", selectInput(cfg.mode || "detail", [
        { value: "detail", label: "detail" }, { value: "diff", label: "diff" }, { value: "files", label: "files" },
        { value: "commits", label: "commits" }, { value: "comments", label: "comments" }, { value: "reviews", label: "reviews" },
        { value: "ci", label: "ci" },
      ], (v) => { cfg.mode = v; markDirty(); })));
    } else if (node.type === "input.shortcut_story") {
      els.inspector.appendChild(field("Mode", selectInput(cfg.mode || "detail", [
        { value: "detail", label: "detail" }, { value: "comments", label: "comments" }, { value: "search", label: "search" },
      ], (v) => { cfg.mode = v; markDirty(); })));
      els.inspector.appendChild(field("Story id (detail/comments)", textInput(cfg.id, (v) => { cfg.id = v; markDirty(); }, "12345")));
      els.inspector.appendChild(field("Query (search)", textInput(cfg.query, (v) => { cfg.query = v; markDirty(); })));
      els.inspector.appendChild(field("Limit (search)", numberInput(cfg.limit, (v) => { cfg.limit = v; markDirty(); }, "10")));
    } else if (node.type === "llm.prompt") {
      const models = modelOptions();
      if (cfg.model && !models.some((m) => m.value === cfg.model)) {
        models.push({ value: cfg.model, label: cfg.model });
      }
      els.inspector.appendChild(field(
        "Model (provider/model)",
        selectInput(cfg.model || (models[0] && models[0].value) || "", models, (v) => { cfg.model = v; markDirty(); }),
      ));
      els.inspector.appendChild(field("System prompt (optional)", textArea(cfg.system, (v) => { cfg.system = v; markDirty(); }, 3)));
      const tmpl = textArea(cfg.template, (v) => { cfg.template = v; markDirty(); }, 6);
      tmpl.id = "bp-inspector-template";
      tmpl.spellcheck = false;
      wireTemplateAutocomplete(tmpl, node);
      els.inspector.appendChild(field("Template — {{port}} injects upstream outputs", tmpl));
      els.inspector.appendChild(field("Temperature (0-2, optional)", numberInput(cfg.temperature, (v) => { cfg.temperature = v; markDirty(); }, "0.7")));
      els.inspector.appendChild(field("Max tokens (optional)", numberInput(cfg.max_tokens, (v) => { cfg.max_tokens = v; markDirty(); }, "4096")));
      els.inspector.appendChild(field("On error", selectInput(cfg.on_error || "stop", [
        { value: "stop", label: "stop the run" }, { value: "skip", label: "skip this node" },
      ], (v) => { cfg.on_error = v; markDirty(); })));
    } else if (node.type === "output.text") {
      els.inspector.appendChild(field("Format", selectInput(cfg.format || "markdown", [
        { value: "markdown", label: "markdown" }, { value: "text", label: "text" },
      ], (v) => { cfg.format = v; markDirty(); })));
    }

    const ports = incomingEdges(node.id).map((e) => e.to_port);
    if (d && d.category === "llm" && ports.length) {
      const wrap = document.createElement("div");
      wrap.className = "tasks-placeholders";
      const span = document.createElement("span");
      span.textContent = "Connected ports:";
      wrap.appendChild(span);
      const chips = document.createElement("span");
      chips.className = "tasks-placeholder-chips";
      for (const p of ports) {
        const chip = document.createElement("code");
        chip.className = "tasks-var-chip";
        chip.textContent = `{{${p}}}`;
        chips.appendChild(chip);
      }
      wrap.appendChild(chips);
      els.inspector.appendChild(wrap);
    }

    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "ghost danger";
    delBtn.textContent = "Delete node";
    delBtn.addEventListener("click", () => removeNode(node.id));
    els.inspector.appendChild(delBtn);
  }

  function wireTemplateAutocomplete(ta, node) {
    let menu = null;
    function closeMenu() {
      if (menu) { menu.remove(); menu = null; }
    }
    ta.addEventListener("input", () => {
      const caret = ta.selectionStart;
      const before = ta.value.slice(0, caret);
      const m = before.match(/\{\{([a-z0-9-_]*)$/);
      if (!m) { closeMenu(); return; }
      const ports = incomingEdges(node.id).map((e) => e.to_port);
      const matches = ports.filter((p) => p.startsWith(m[1]));
      if (matches.length === 0) { closeMenu(); return; }
      closeMenu();
      menu = document.createElement("ul");
      menu.className = "bp-autocomplete";
      for (const p of matches) {
        const li = document.createElement("li");
        li.textContent = `{{${p}}}`;
        li.addEventListener("mousedown", (ev) => {
          ev.preventDefault();
          const start = caret - m[0].length;
          ta.value = ta.value.slice(0, start) + `{{${p}}}` + ta.value.slice(caret);
          ta.selectionStart = ta.selectionEnd = start + p.length + 4;
          node.config.template = ta.value;
          markDirty();
          closeMenu();
          ta.focus();
        });
        menu.appendChild(li);
      }
      ta.parentNode.appendChild(menu);
    });
    ta.addEventListener("blur", () => setTimeout(closeMenu, 150));
  }

  async function loadDescriptors() {
    try {
      const body = await apiFetch(META_PATH);
      descriptors = {};
      for (const d of (body && body.data) || []) descriptors[d.type] = d;
    } catch (_e) {
      descriptors = {
        "input.text": { type: "input.text", category: "input", input_ports: [], has_output: true, hint: "Text" },
        "llm.prompt": { type: "llm.prompt", category: "llm", input_ports: ["input"], has_output: true, hint: "LLM" },
        "output.text": { type: "output.text", category: "output", input_ports: ["in"], has_output: false, hint: "Output" },
      };
    }
    renderPalette();
  }

  function renderPalette() {
    if (!els.palette) return;
    const groups = { input: [], llm: [], output: [] };
    for (const d of Object.values(descriptors)) {
      (groups[d.category] || groups.llm).push(d);
    }
    const labels = { input: "Inputs", llm: "Process", output: "Outputs" };
    const hook = window.__nagentBpEditorView;
    if (hook) {
      hook.setPalette(
        ["input", "llm", "output"]
          .filter((cat) => groups[cat].length)
          .map((cat) => ({
            cat,
            label: labels[cat],
            items: groups[cat].map((d) => ({ type: d.type, hint: d.hint || "" })),
          })),
      );
      return;
    }
    els.palette.textContent = "";
    for (const cat of ["input", "llm", "output"]) {
      const list = groups[cat];
      if (!list.length) continue;
      const h = document.createElement("h4");
      h.textContent = labels[cat];
      els.palette.appendChild(h);
      for (const d of list) {
        const item = document.createElement("button");
        item.type = "button";
        item.className = "bp-palette-item";
        item.title = d.hint || d.type;
        const name = document.createElement("span");
        name.className = "bp-palette-name";
        name.textContent = d.type;
        const hint = document.createElement("span");
        hint.className = "bp-palette-hint";
        hint.textContent = d.hint || "";
        item.appendChild(name);
        item.appendChild(hint);
        item.addEventListener("click", () => {
          addNode(d.type, smartPosition(d.type));
        });
        els.palette.appendChild(item);
      }
    }
  }

  function serializeGraph() {
    return {
      version: 1,
      nodes: (bp.graph.nodes || []).map((n) => ({
        id: n.id,
        type: n.type,
        name: n.name,
        position: { x: n.position.x, y: n.position.y },
        config: n.config || {},
      })),
      edges: (bp.graph.edges || []).map((e) => ({ ...e })),
    };
  }

  function markValidationError(message) {
    errorMarks = { nodes: new Set(), edges: new Set() };
    const re = /`([^`]+)`/g;
    let m;
    while ((m = re.exec(message || "")) !== null) {
      const id = m[1];
      if (nodeById(id)) errorMarks.nodes.add(id);
      else if (edgeById(id)) errorMarks.edges.add(id);
    }
    renderAll();
  }

  async function save() {
    if (!bp) return;
    setStatus("Saving…", "loading");
    try {
      const updated = await apiFetch(`${BASE_PATH}/${encodeURIComponent(bp.name)}`, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: bp.name, description: bp.description || "", graph: serializeGraph() }),
      });
      bp = updated;
      markClean();
      errorMarks = { nodes: new Set(), edges: new Set() };
      setStatus("Saved.", "ok");
      renderAll();
      document.dispatchEvent(new CustomEvent("blueprints-changed"));
    } catch (err) {
      setStatus(`Could not save: ${err.message}`, "error");
      markValidationError(err.message);
    }
  }

  async function duplicate() {
    if (!bp) return;
    const name = window.nagentPrompt
      ? await window.nagentPrompt(`Name for the copy of ${bp.name}?`, `${bp.name}-copy`, { confirmLabel: "Duplicate" })
      : null;
    if (!name) return;
    try {
      const created = await apiFetch(`${BASE_PATH}/${encodeURIComponent(bp.name)}/duplicate`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ name: name.trim().toLowerCase() }),
      });
      document.dispatchEvent(new CustomEvent("blueprints-changed"));
      setStatus(`Duplicated to ${created.name}.`, "ok");
      if (window.__nagentBlueprints?.openEditor) window.__nagentBlueprints.openEditor(created.name);
    } catch (err) {
      setStatus(`Could not duplicate: ${err.message}`, "error");
    }
  }

  async function deleteCurrent() {
    if (!bp) return;
    const ok = await window.nagentConfirm(`Delete the blueprint ${bp.name}?`, { confirmLabel: "Delete" });
    if (!ok) return;
    try {
      await apiFetch(`${BASE_PATH}/${encodeURIComponent(bp.name)}`, { method: "DELETE" });
      document.dispatchEvent(new CustomEvent("blueprints-changed"));
      if (window.__nagentBlueprints?.showList) window.__nagentBlueprints.showList();
    } catch (err) {
      setStatus(`Could not delete: ${err.message}`, "error");
    }
  }

  function load(blueprint) {
    bp = JSON.parse(JSON.stringify(blueprint));
    if (!bp.graph || typeof bp.graph !== "object") bp.graph = { version: 1, nodes: [], edges: [] };
    if (!Array.isArray(bp.graph.nodes)) bp.graph.nodes = [];
    if (!Array.isArray(bp.graph.edges)) bp.graph.edges = [];
    if (bp.graph.version !== 1) bp.graph.version = 1;
    for (const n of bp.graph.nodes) {
      if (!n.position) n.position = { x: 40, y: 40 };
      if (!n.config) n.config = {};
      delete n.__runStatus;
      delete n.__runStatusText;
    }
    const maxN = bp.graph.nodes.reduce((acc, n) => {
      const m = /^n(\d+)$/.exec(n.id);
      return m ? Math.max(acc, Number(m[1])) : acc;
    }, 0);
    const maxE = bp.graph.edges.reduce((acc, e) => {
      const m = /^e(\d+)$/.exec(e.id);
      return m ? Math.max(acc, Number(m[1])) : acc;
    }, 0);
    idCounter = Math.max(maxN, maxE) + 1;
    selectedNodeId = null;
    selectedEdgeId = null;
    errorMarks = { nodes: new Set(), edges: new Set() };
    view = { x: 30, y: 30, k: 1 };
    markClean();
    setStatus("", "");
    if (els.select) els.select.value = bp.name;
    watchCanvasSize();
    syncCanvasSize();
    renderAll();
  }

  function unload() {
    bp = null;
    selectedNodeId = null;
    selectedEdgeId = null;
    if (els.canvas) els.canvas.textContent = "";
    if (els.inspector) els.inspector.textContent = "";
    if (els.palette) els.palette.textContent = "";
  }

  function setNodeState(nodeId, state, info) {
    const node = bp && nodeById(nodeId);
    const g = els.canvas && els.canvas.querySelector(`g.bp-node[data-node="${nodeId}"]`);
    if (!g) return;
    g.classList.remove("running", "done", "failed", "skipped");
    if (state) g.classList.add(state);
    if (node) {
      node.__runStatus = state || null;
      node.__runStatusText = info || "";
    }
    const status = g.querySelector(".bp-node-status");
    if (status) status.textContent = info || "";
    for (const e of incomingEdges(nodeId)) {
      const path = els.canvas.querySelector(`path.bp-edge[data-edge="${e.id}"]`);
      if (path) {
        path.classList.remove("flow");
        if (state === "running" || state === "done") path.classList.add("flow");
      }
    }
  }

  function resetNodeStates() {
    if (!bp || !els.canvas) return;
    for (const n of bp.graph.nodes) {
      delete n.__runStatus;
      delete n.__runStatusText;
    }
    for (const g of els.canvas.querySelectorAll("g.bp-node")) {
      g.classList.remove("running", "done", "failed", "skipped");
      const status = g.querySelector(".bp-node-status");
      if (status) status.textContent = "";
    }
    for (const p of els.canvas.querySelectorAll("path.bp-edge")) p.classList.remove("flow");
  }

  let canvasResizeObserver = null;

  function syncCanvasSize() {
    if (!els.canvas || !els.canvasWrap) return;
    const r = els.canvasWrap.getBoundingClientRect();
    if (r.width > 0 && r.height > 0) {
      els.canvas.setAttribute("width", String(Math.floor(r.width)));
      els.canvas.setAttribute("height", String(Math.floor(r.height)));
    }
  }

  function watchCanvasSize() {
    if (!els.canvas || !els.canvasWrap || typeof ResizeObserver !== "function") return;
    if (canvasResizeObserver) canvasResizeObserver.disconnect();
    canvasResizeObserver = new ResizeObserver(syncCanvasSize);
    canvasResizeObserver.observe(els.canvasWrap);
  }

  function wire() {
    if (els.canvas) {
      els.canvas.addEventListener("pointerdown", onCanvasPointerDown);
      els.canvas.addEventListener("pointermove", onPointerMove);
      els.canvas.addEventListener("pointerup", onPointerUp);
      els.canvas.addEventListener("wheel", onWheel, { passive: false });
    }
    watchCanvasSize();
    document.addEventListener("keydown", onKeyDown);
    if (els.saveBtn) els.saveBtn.addEventListener("click", save);
    if (els.runBtn) els.runBtn.addEventListener("click", () => { if (bp && window.__nagentBlueprintRun?.start) window.__nagentBlueprintRun.start(bp.name); });
    if (els.dupBtn) els.dupBtn.addEventListener("click", duplicate);
    if (els.delBtn) els.delBtn.addEventListener("click", deleteCurrent);
    if (els.runsBtn) els.runsBtn.addEventListener("click", () => { if (bp && window.__nagentBlueprintRun?.showHistory) window.__nagentBlueprintRun.showHistory(bp.name); });
  }

  wire();
  loadDescriptors();

  // Palette item clicks come from the Vue island
  // (blueprint-editor-view.js) as document events; `document`
  // survives shell re-clones, so guard with a window expando.
  if (!window.__nagentBpAddNodeWired) {
    window.__nagentBpAddNodeWired = true;
    document.addEventListener("nagent:bp-add-node", (e) => {
      const type = e.detail?.type;
      if (type) addNode(type, smartPosition(type));
    });
  }

  globalThis.__nagentBlueprintEditor = {
    load,
    unload,
    current: () => bp,
    currentName: () => (bp ? bp.name : null),
    isDirty: () => dirty,
    save,
    setNodeState,
    resetNodeStates,
    onGraphChanged: (cb) => changeListeners.push(cb),
    serializeGraph,
  };
})();
