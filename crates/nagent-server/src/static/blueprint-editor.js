import { bpEditorView, bpInspector } from "/static/blueprint-editor-view.js";
import { nagentFeatures } from "/static/chat/features.js";
// Benign import cycles: blueprints-view.js imports `blueprintEditor` from
// this module (and this module imports `blueprintsView` back), and
// blueprint-run.js forms the same pair with `blueprintRun`. Every
// cross-module call happens after evaluation (event handlers, async flows),
// never at module load time.
import { blueprintsView } from "/static/blueprints-view.js";
import { blueprintRun } from "/static/blueprint-run.js";

export const blueprintEditor = (function () {
  "use strict";

  const NODE_W = 190;
  const TITLE_H = 40;
  const PORT_H = 22;
  const META_PATH = "/api/blueprints/meta/node-types";
  const BASE_PATH = "/api/blueprints";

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

  const toolArgsMode = new Map();

  const SVGNS = "http://www.w3.org/2000/svg";

  function apiFetch(path, options) {
    return window.nagentApi.request(path, options);
  }

  function setStatus(message, state) {
    bpEditorView.setStatus(message || "", state || "");
  }

  function setTitle(t) {
    bpEditorView.setTitle(t);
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
    if (d.category === "tool") {
      const declared = (d.input_ports || []).slice();
      const used = incomingEdges(node.id)
        .map((e) => e.to_port)
        .filter((p) => !declared.includes(p));
      return declared.concat(used);
    }
    return d.input_ports || [];
  }

  function outputPortsOf(node) {
    const d = desc(node.type);
    if (!d || !d.has_output) return [];
    const declared = (d.output_ports || []).map((p) => p.name);
    return ["out"].concat(declared.filter((n) => n !== "out"));
  }

  function inputPortType(node, port) {
    const d = desc(node.type);
    const ipt = d && d.input_port_types;
    if (ipt && Object.prototype.hasOwnProperty.call(ipt, port)) return ipt[port];
    return "text";
  }

  function outputPortType(node, port) {
    const d = desc(node.type);
    if (port === "out") return "text";
    const spec = d && (d.output_ports || []).find((p) => p.name === port);
    return (spec && spec.ty) || "text";
  }

  function edgeTypesCompatible(fromTy, toTy) {
    return toTy === "json" || toTy === "text" || fromTy === toTy;
  }

  function nodeHeight(node) {
    const rows = Math.max(inputPortsOf(node).length, outputPortsOf(node).length, 1);
    return TITLE_H + rows * PORT_H + 6;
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
      default:
        if (type.startsWith("tool.")) return { args: {} };
        return {};
    }
  }

  const CATEGORY_ORDER = { input: 0, tool: 1, llm: 2, output: 3 };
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

  function portNameForTarget(targetNode, sourceNode, dropPort) {
    const d = desc(targetNode.type);
    if (!d) return dropPort || "input";
    const ipt = d.input_port_types || {};
    if (dropPort && Object.prototype.hasOwnProperty.call(ipt, dropPort)) return dropPort;
    if (d.category === "llm" || d.category === "tool") {
      const base = (sourceNode.name || sourceNode.id || "input").trim() || "input";
      return base.replace(/[^a-z0-9-_]/gi, "_").toLowerCase().slice(0, 40) || "input";
    }
    return (d.input_ports || [])[0] || "in";
  }

  function addEdge(fromId, fromPort, toId, toPort) {
    if (!bp || fromId === toId) return;
    const from = nodeById(fromId);
    const to = nodeById(toId);
    if (!from || !to) return;
    const fd = desc(from.type);
    if (!fd || !fd.has_output) return;
    bp.graph.edges = (bp.graph.edges || []).filter((e) => !(e.to === toId && e.to_port === toPort));
    bp.graph.edges.push({ id: uniqueId("e"), from: fromId, from_port: fromPort, to: toId, to_port: toPort });
    markDirty();
    renderAll();
  }

  function markDirty() {
    dirty = true;
    setTitle(`${bp.name} *`);
    for (const cb of changeListeners) { try { cb(); } catch (_e) {   } }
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
    if (isOutput) {
      const ports = outputPortsOf(node);
      const idx = Math.max(0, ports.indexOf(port));
      return { x: node.position.x + NODE_W, y: node.position.y + TITLE_H + idx * PORT_H + PORT_H / 2 };
    }
    const ports = inputPortsOf(node);
    const idx = Math.max(0, ports.indexOf(port));
    return { x: node.position.x, y: node.position.y + TITLE_H + idx * PORT_H + PORT_H / 2 };
  }

  function addTypeChip(g, lbl, cy, ptype, isOutput) {
    if (!ptype || ptype === "text") return;
    const labelW = (lbl.textContent || "").length * 5.6;
    if (labelW > NODE_W - 60) return;
    const x = isOutput ? NODE_W - 12 - labelW - 5 : 12 + labelW + 5;
    const chip = svgEl("text", { x, y: cy + 4, class: `bp-port-type bp-port-type--${ptype}`, "text-anchor": isOutput ? "end" : "start" }, g);
    chip.textContent = ptype;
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
    svgEl("path", { d: "M 24 0 L 0 0 0 24", fill: "none", style: "stroke: var(--bp-grid, var(--border));", "stroke-width": 1 }, pattern);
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
        const ptype = inputPortType(node, port);
        const pin = svgEl("circle", { cx: 0, cy, r: 6, class: `bp-pin bp-pin-in bp-pin--${ptype}`, "data-node": node.id, "data-port": port }, g);
        pin.addEventListener("pointerdown", (ev) => {
          ev.stopPropagation();
          startEdgeDrag(ev, node.id, port, false);
        });
        const lbl = svgEl("text", { x: 12, y: cy + 4, class: "bp-port-label" }, g);
        lbl.textContent = fitText(port, NODE_W - 24, 5.6);
        addTypeChip(g, lbl, cy, ptype, false);
      });
      outputPortsOf(node).forEach((port, i) => {
        const cy = TITLE_H + i * PORT_H + PORT_H / 2;
        const ptype = outputPortType(node, port);
        const pin = svgEl("circle", { cx: NODE_W, cy, r: 6, class: `bp-pin bp-pin-out bp-pin--${ptype}`, "data-node": node.id, "data-port": port }, g);
        pin.addEventListener("pointerdown", (ev) => {
          ev.stopPropagation();
          startEdgeDrag(ev, node.id, port, true);
        });
        const lbl = svgEl("text", { x: NODE_W - 12, y: cy + 4, class: "bp-port-label out", "text-anchor": "end" }, g);
        lbl.textContent = fitText(port, NODE_W - 24, 5.6);
        addTypeChip(g, lbl, cy, ptype, true);
      });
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

  function startEdgeDrag(ev, fromNodeId, port, isOutput) {
    const from = nodeById(fromNodeId);
    if (!from) return;
    const d = desc(from.type);
    if (isOutput) {
      if (!d || !d.has_output) return;
      const a = pinPos(from, port, true);
      pendingEdge = { fromId: fromNodeId, fromPort: port, path: svgEl("path", { class: "bp-edge pending" }, els.canvas.querySelector("#bp-viewport")) };
      updatePendingEdge(a);
      drag = { kind: "edge", fromId: fromNodeId, fromPort: port };
      markDragCompat(outputPortType(from, port), true);
      els.canvas.setPointerCapture(ev.pointerId);
    } else {
      drag = { kind: "edge", fromId: null, toId: fromNodeId, toPort: port };
      markDragCompat(inputPortType(from, port), false);
      els.canvas.setPointerCapture(ev.pointerId);
    }
  }

  function markDragCompat(dragTy, draggingFromOutput) {
    const cls = draggingFromOutput ? "bp-pin-in" : "bp-pin-out";
    for (const pin of els.canvas.querySelectorAll("." + cls)) {
      const node = nodeById(pin.getAttribute("data-node"));
      if (!node) continue;
      const port = pin.getAttribute("data-port");
      const otherTy = draggingFromOutput ? inputPortType(node, port) : outputPortType(node, port);
      const ok = draggingFromOutput
        ? edgeTypesCompatible(dragTy, otherTy)
        : edgeTypesCompatible(otherTy, dragTy);
      pin.classList.add(ok ? "bp-pin-ok" : "bp-pin-bad");
    }
  }

  function clearDragCompat() {
    for (const pin of els.canvas.querySelectorAll(".bp-pin-ok, .bp-pin-bad")) {
      pin.classList.remove("bp-pin-ok", "bp-pin-bad");
    }
  }

  function rejectEdgeDrag(fromNode, fromPort, toNode, toPort) {
    const msg = `Incompatible ports: ${(fromNode.name || fromNode.id)}.${fromPort} (${outputPortType(fromNode, fromPort)}) → ${(toNode.name || toNode.id)}.${toPort} (${inputPortType(toNode, toPort)})`;
    if (window.nagentUi && window.nagentUi.n) window.nagentUi.n(msg, "error");
    else setStatus(msg, "error");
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

  const activePointers = new Map();
  let pinch = null;

  function pinchState() {
    if (activePointers.size !== 2) return null;
    const [a, b] = [...activePointers.values()];
    const dist = Math.hypot(a.x - b.x, a.y - b.y);
    const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    return { dist, mid };
  }

  function applyPinch() {
    const st = pinchState();
    if (!st || !pinch) return;
    const rect = els.canvas.getBoundingClientRect();
    const mx = st.mid.x - rect.left;
    const my = st.mid.y - rect.top;
    const k2 = Math.min(2.5, Math.max(0.25, pinch.startK * (st.dist / pinch.startDist)));
    const cx = pinch.startMid.x - rect.left;
    const cy = pinch.startMid.y - rect.top;
    view.x = mx - ((cx - pinch.startViewX) / pinch.startK) * k2;
    view.y = my - ((cy - pinch.startViewY) / pinch.startK) * k2;
    view.k = k2;
    applyView();
  }

  function onPointerMove(ev) {
    lastMouse = { x: ev.clientX, y: ev.clientY };
    activePointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
    if (activePointers.size === 2 && !pinch) {
      const st = pinchState();
      if (st && drag && drag.kind === "pan") {
        pinch = { startDist: st.dist, startK: view.k, startMid: st.mid, startViewX: view.x, startViewY: view.y };
        drag = null;
      }
    }
    if (pinch) {
      applyPinch();
      return;
    }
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
      if (pendingEdge) updatePendingEdge(pinPos(drag.node, pendingEdge.fromPort || "out", true));
    } else if (drag.kind === "edge" && pendingEdge) {
      const from = nodeById(drag.fromId);
      if (from) updatePendingEdge(pinPos(from, drag.fromPort || "out", true));
    }
  }

  function onPointerUp(ev) {
    activePointers.delete(ev.pointerId);
    if (pinch && activePointers.size < 2) {
      pinch = null;
      try { els.canvas.releasePointerCapture(ev.pointerId); } catch (_e) {   }
      return;
    }
    if (!drag) return;
    if (drag.kind === "edge") {
      const el = document.elementFromPoint(ev.clientX, ev.clientY);
      const pin = el && el.classList && el.classList.contains("bp-pin") ? el : null;
      if (pendingEdge && pin && pin.classList.contains("bp-pin-in")) {
        const toId = pin.getAttribute("data-node");
        const port = pin.getAttribute("data-port");
        const fromNode = nodeById(drag.fromId);
        const toNode = nodeById(toId);
        const toPort = portNameForTarget(toNode, fromNode, port);
        if (
          fromNode && toNode &&
          !edgeTypesCompatible(outputPortType(fromNode, drag.fromPort), inputPortType(toNode, toPort))
        ) {
          rejectEdgeDrag(fromNode, drag.fromPort, toNode, toPort);
        } else {
          addEdge(drag.fromId, drag.fromPort, toId, toPort);
        }
      } else if (drag.fromId === null && drag.toId && pin && pin.classList.contains("bp-pin-out")) {
        const fromId = pin.getAttribute("data-node");
        const fromPort = pin.getAttribute("data-port");
        const fromNode = nodeById(fromId);
        const toNode = nodeById(drag.toId);
        const toPort = portNameForTarget(toNode, fromNode, drag.toPort);
        if (
          fromNode && toNode &&
          !edgeTypesCompatible(outputPortType(fromNode, fromPort), inputPortType(toNode, toPort))
        ) {
          rejectEdgeDrag(fromNode, fromPort, toNode, toPort);
        } else {
          addEdge(fromId, fromPort, drag.toId, toPort);
        }
      }
      if (pendingEdge && pendingEdge.path) pendingEdge.path.remove();
      pendingEdge = null;
      clearDragCompat();
    } else if (drag.kind === "node") {
      markDirty();
      renderInspector();
    }
    drag = null;
    try { els.canvas.releasePointerCapture(ev.pointerId); } catch (_e) {   }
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
      activePointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
      selectedNodeId = null;
      selectedEdgeId = null;
      drag = { kind: "pan", startX: ev.clientX, startY: ev.clientY, startViewX: view.x, startViewY: view.y };
      els.canvas.setPointerCapture(ev.pointerId);
      renderAll();
    }
  }

  function onPointerCancel(ev) {
    activePointers.delete(ev.pointerId);
    if (pinch && activePointers.size < 2) pinch = null;
    if (drag) drag = null;
    pendingEdge = null;
    clearDragCompat();
    try { els.canvas.releasePointerCapture(ev.pointerId); } catch (_e) {   }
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

  function modelGroups() {
    const feats = nagentFeatures || {};
    if (Array.isArray(feats.llm_model_groups) && feats.llm_model_groups.length > 0) {
      return feats.llm_model_groups.map((g) => ({
        provider: g.provider,
        scope: g.scope,
        label: g.label,
        models: (g.models || []).slice(),
      }));
    }
    return [{ provider: "internal", label: "Internal", models: (feats.llm_models || []).map((id) => ({ id, full_id: `internal/${id}` })) }];
  }

  function inspectorFields(node, cfg) {
    const fields = [{ key: "name", type: "text", label: "Name", value: node.name || "" }];
    if (node.type === "input.text") {
      fields.push({ key: "text", type: "textarea", label: "Text (default; overridable per run)", value: cfg.text || "", rows: 5 });
    } else if (node.type === "input.github_pr") {
      fields.push({ key: "repo", type: "text", label: "Repo (owner/repo)", value: cfg.repo || "", placeholder: "owner/repo" });
      fields.push({ key: "number", type: "text", label: 'PR number (or "latest")', value: cfg.number || "", placeholder: "42 or latest" });
      fields.push({ key: "account", type: "select", label: "Account", value: cfg.account || "default", options: [{ value: "default", label: "default" }] });
      fields.push({ key: "mode", type: "select", label: "Mode", value: cfg.mode || "detail", options: [
        { value: "detail", label: "detail" }, { value: "diff", label: "diff" }, { value: "files", label: "files" },
        { value: "commits", label: "commits" }, { value: "comments", label: "comments" }, { value: "reviews", label: "reviews" },
        { value: "ci", label: "ci" },
      ] });
    } else if (node.type === "input.shortcut_story") {
      fields.push({ key: "mode", type: "select", label: "Mode", value: cfg.mode || "detail", options: [
        { value: "detail", label: "detail" }, { value: "comments", label: "comments" }, { value: "search", label: "search" },
      ] });
      fields.push({ key: "id", type: "text", label: "Story id (detail/comments)", value: cfg.id ?? "", placeholder: "12345" });
      fields.push({ key: "query", type: "text", label: "Query (search)", value: cfg.query || "" });
      fields.push({ key: "limit", type: "number", label: "Limit (search)", value: cfg.limit ?? "", placeholder: "10" });
    } else if (node.type === "llm.prompt") {
      const groups = modelGroups();
      const options = [];
      for (const g of groups) {
        for (const m of g.models || []) {
          options.push({ value: m.full_id || `${g.provider}/${m.id}`, label: m.full_id || m.id });
        }
      }
      if (cfg.model && !options.some((o) => o.value === cfg.model)) {
        groups[0].models.push({ id: cfg.model, full_id: cfg.model });
        options.push({ value: cfg.model, label: cfg.model });
      }
      fields.push({
        key: "model",
        type: "model",
        label: "Model (provider/model)",
        value: cfg.model || (options[0] && options[0].value) || "",
        options,
        groups,
      });
      fields.push({ key: "system", type: "textarea", label: "System prompt (optional)", value: cfg.system || "", rows: 3 });
      fields.push({ key: "template", type: "textarea", label: "Template — {{port}} injects upstream outputs", value: cfg.template || "", rows: 6, id: "bp-inspector-template", spellcheck: false });
      fields.push({ key: "temperature", type: "number", label: "Temperature (0-2, optional)", value: cfg.temperature ?? "", placeholder: "0.7" });
      fields.push({ key: "max_tokens", type: "number", label: "Max tokens (optional)", value: cfg.max_tokens ?? "", placeholder: "4096" });
      fields.push({ key: "on_error", type: "select", label: "On error", value: cfg.on_error || "stop", options: [
        { value: "stop", label: "stop the run" }, { value: "skip", label: "skip this node" },
      ] });
    } else if (node.type === "output.text") {
      fields.push({ key: "format", type: "select", label: "Format", value: cfg.format || "markdown", options: [
        { value: "markdown", label: "markdown" }, { value: "text", label: "text" },
      ] });
    } else if (node.type.startsWith("tool.")) {
      const props = toolSchemaProperties(node);
      const hasForm = Object.keys(props).length > 0;
      const mode = hasForm ? toolArgsMode.get(node.id) || "form" : "raw";
      const wired = wiredArgs(node);
      if (hasForm) {
        fields.push({ key: "__args_mode", type: "select", label: "Args editor", value: mode, options: [
          { value: "form", label: "Form (from agent schema)" }, { value: "raw", label: "Raw JSON" },
        ] });
      }
      const argsObj = cfg.args && typeof cfg.args === "object" && !Array.isArray(cfg.args) ? cfg.args : {};
      if (hasForm && mode === "form") {
        const required = toolSchemaRequired(node);
        for (const [prop, ps] of Object.entries(props)) {
          if (wired[prop] !== undefined) {
            fields.push({
              key: `wired:${prop}`,
              type: "locked",
              label: prop + (required.includes(prop) ? " *" : ""),
              value: wired[prop],
              hint: "Wired from an incoming edge — the edge value replaces this argument at run time.",
            });
            continue;
          }
          const label = (ps.title || ps.description || prop) + (required.includes(prop) ? " *" : "");
          const cur = argsObj[prop];
          const ptype = ps.type || "string";
          if (ptype === "boolean") {
            fields.push({ key: `arg:${prop}`, type: "select", label, value: cur === undefined ? "" : String(!!cur), options: [
              { value: "", label: "(unset)" }, { value: "true", label: "true" }, { value: "false", label: "false" },
            ] });
          } else if (Array.isArray(ps.enum)) {
            fields.push({ key: `arg:${prop}`, type: "select", label, value: cur === undefined ? "" : String(cur), options: [
              { value: "", label: "(unset)" },
              ...ps.enum.map((v) => ({ value: String(v), label: String(v) })),
            ] });
          } else if (ptype === "integer" || ptype === "number") {
            fields.push({ key: `arg:${prop}`, type: "number", label, value: cur ?? "", placeholder: ps.example !== undefined ? String(ps.example) : "" });
          } else {
            fields.push({ key: `arg:${prop}`, type: "text", label, value: cur === undefined || cur === null ? "" : String(cur), placeholder: "text or {{port}}" });
          }
        }
      } else {
        fields.push({
          key: "args",
          type: "textarea",
          label: "Args (JSON object; {{input}} injects the upstream output)",
          value: JSON.stringify(argsObj, null, 2),
          rows: 8,
          spellcheck: false,
        });
      }
      fields.push({ key: "on_error", type: "select", label: "On error", value: cfg.on_error || "stop", options: [
        { value: "stop", label: "stop the run" }, { value: "skip", label: "skip this node" },
      ] });
    }
    return fields;
  }

  function toolSchema(node) {
    const d = desc(node.type);
    const s = d && d.schema;
    return s && typeof s === "object" ? s : null;
  }

  function toolSchemaProperties(node) {
    const s = toolSchema(node);
    const p = s && s.properties;
    if (!p || typeof p !== "object") return {};
    const out = {};
    for (const [k, v] of Object.entries(p)) {
      if (!v || typeof v !== "object") continue;
      const t = v.type || "string";
      if (t === "object" || t === "array") continue;
      out[k] = v;
    }
    return out;
  }

  function toolSchemaRequired(node) {
    const s = toolSchema(node);
    return s && Array.isArray(s.required) ? s.required : [];
  }

  function wiredArgs(node) {
    const d = desc(node.type);
    const ipt = d && d.input_port_types;
    const out = {};
    if (!ipt) return out;
    for (const e of incomingEdges(node.id)) {
      if (Object.prototype.hasOwnProperty.call(ipt, e.to_port)) {
        const src = nodeById(e.from);
        out[e.to_port] = src ? (src.name || src.id) : e.from;
      }
    }
    return out;
  }

  let inspectorModel = null;

  function renderInspector() {
    if (!els.inspector) return;
    const node = selectedNodeId ? nodeById(selectedNodeId) : null;
    if (!node || !bp) {
      inspectorModel = {
        title: "",
        empty: bp ? "Select a node to edit its configuration." : "",
        fields: [],
        ports: [],
        canDelete: false,
        onField() {},
        onDelete() {},
      };
      bpInspector.setModel(inspectorModel);
      return;
    }
    const cfg = ensureConfig(node);
    const d = desc(node.type);
    const fields = inspectorFields(node, cfg);
    inspectorModel = {
      title: node.type,
      empty: "",
      fields,
      ports: d && (d.category === "llm" || d.category === "tool") ? incomingEdges(node.id).map((e) => `{{${e.to_port}}}`) : [],
      canDelete: true,
      onField(key, value) {
        if (key === "name") {
          node.name = value;
          markDirty();
          renderCanvas();
          return;
        }
        if (key === "args") {
          try {
            const parsed = JSON.parse(value);
            cfg.args = parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : value;
          } catch (_e) {
            cfg.args = value;
          }
          markDirty();
          return;
        }
        if (key === "__args_mode") {
          toolArgsMode.set(node.id, value === "raw" ? "raw" : "form");
          renderInspector();
          return;
        }
        if (key.startsWith("arg:")) {
          const prop = key.slice(4);
          if (!cfg.args || typeof cfg.args !== "object" || Array.isArray(cfg.args)) cfg.args = {};
          const ps = (toolSchemaProperties(node) || {})[prop] || {};
          const t = ps.type || "string";
          if (value === "" || value === undefined || value === null) {
            delete cfg.args[prop];
          } else if (t === "boolean") {
            cfg.args[prop] = value === true || value === "true";
          } else if (t === "integer" || t === "number") {
            const n = Number(value);
            if (Number.isFinite(n)) cfg.args[prop] = t === "integer" ? Math.trunc(n) : n;
            else delete cfg.args[prop];
          } else if (Array.isArray(ps.enum)) {
            const orig = ps.enum.find((v) => String(v) === String(value));
            cfg.args[prop] = orig === undefined ? value : orig;
          } else {
            cfg.args[prop] = String(value);
          }
          markDirty();
          return;
        }
        cfg[key] = value;
        markDirty();
      },
      onDelete() {
        removeNode(node.id);
      },
    };
    bpInspector.setModel(inspectorModel);
    if (node.type === "input.github_pr") {
      apiFetch("/api/integrations/github/accounts")
        .then((body) => {
          const accounts = (body && body.accounts) || [];
          const f = inspectorModel && inspectorModel.fields.find((x) => x.key === "account");
          if (!f) return;
          f.options = [{ value: "default", label: "default" }].concat(
            accounts.map((a) => ({ value: a.name, label: a.is_default ? `${a.name} (default)` : a.name })),
          );
          if (cfg.account && accounts.some((a) => a.name === cfg.account)) f.value = cfg.account;
        })
        .catch(() => {});
    }
    requestAnimationFrame(() => {
      const ta = document.getElementById("bp-inspector-template");
      if (ta && !ta.__bpAutocompleteWired) {
        ta.__bpAutocompleteWired = true;
        wireTemplateAutocomplete(ta, node);
      }
    });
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
    const groups = { input: [], tool: [], llm: [], output: [] };
    for (const d of Object.values(descriptors)) {
      (groups[d.category] || groups.llm).push(d);
    }
    const labels = { input: "Inputs", tool: "Tools", llm: "Process", output: "Outputs" };
    bpEditorView.setPalette(
      ["input", "tool", "llm", "output"]
        .filter((cat) => groups[cat].length)
        .map((cat) => ({
          cat,
          label: labels[cat],
          items: groups[cat].map((d) => ({ type: d.type, hint: d.hint || "" })),
        })),
    );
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
        body: {
          name: bp.name,
          description: bp.description || "",
          graph: serializeGraph(),
          skills: bp.skills || null,
        },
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
        body: { name: name.trim().toLowerCase() },
      });
      document.dispatchEvent(new CustomEvent("blueprints-changed"));
      setStatus(`Duplicated to ${created.name}.`, "ok");
      blueprintsView.openEditor(created.name);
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
      blueprintsView.showList();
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
      els.canvas.addEventListener("pointercancel", onPointerCancel);
      els.canvas.addEventListener("wheel", onWheel, { passive: false });
    }
    watchCanvasSize();
    if (!docWired) {
      docWired = true;
      document.addEventListener("keydown", onKeyDown);
    }
    if (els.saveBtn) els.saveBtn.addEventListener("click", save);
    if (els.runBtn) els.runBtn.addEventListener("click", () => { if (bp) blueprintRun.start(bp.name); });
    if (els.dupBtn) els.dupBtn.addEventListener("click", duplicate);
    if (els.delBtn) els.delBtn.addEventListener("click", deleteCurrent);
  }

  let docWired = false;
  wire();
  loadDescriptors();

  document.addEventListener("nagent:bp-add-node", (e) => {
    const type = e.detail?.type;
    if (type) addNode(type, smartPosition(type));
  });

  // The editor elements live in the app-shell template. As a module this
  // script evaluates once (on the first shell clone); re-wire on every
  // app-shell-mounted so a shell re-clone (re-login) gets fresh elements.
  window.addEventListener("app-shell-mounted", () => {
    wire();
    void loadDescriptors();
  });

  return {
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
