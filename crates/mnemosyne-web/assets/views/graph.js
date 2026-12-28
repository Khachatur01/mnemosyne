// Interactive knowledge graph canvas (Barnes-Hut quadtree force layout,
// zoom/pan/drag, hover neighbor highlighting, and click-to-open entry).

import { api, checkbox, el, entryHref, entryLink, entryTypes, emptyState, navigate, notice, select, setChildren } from "../core.js";

const SVG_NS = "http://www.w3.org/2000/svg";

function swatchDot(color) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 10 10");
  svg.setAttribute("width", "10");
  svg.setAttribute("height", "10");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("graph-swatch-svg");
  const circle = document.createElementNS(SVG_NS, "circle");
  circle.setAttribute("cx", "5");
  circle.setAttribute("cy", "5");
  circle.setAttribute("r", "4.5");
  circle.setAttribute("fill", color);
  svg.appendChild(circle);
  return svg;
}

const GRAPH_PALETTE = [
  "#4353a8",
  "#e07a2f",
  "#c94a4a",
  "#2d8a7e",
  "#4a9043",
  "#c29827",
  "#8e5ea2",
  "#d96b8c",
  "#8c654d",
  "#5a8fb8",
];

const LOCAL_DEPTHS = [
  ["1", "1 link away"],
  ["2", "2 links away"],
  ["3", "3 links away"],
  ["all", "Whole graph"],
];

function typeColor(name, typeOrder) {
  let index = typeOrder.indexOf(name);
  if (index < 0) {
    index = [...String(name || "")].reduce((sum, ch) => sum + ch.charCodeAt(0), 0);
  }
  return GRAPH_PALETTE[index % GRAPH_PALETTE.length];
}

function themeColor(name, fallback) {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

function buildQuadtree(nodes) {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const node of nodes) {
    minX = Math.min(minX, node.x);
    minY = Math.min(minY, node.y);
    maxX = Math.max(maxX, node.x);
    maxY = Math.max(maxY, node.y);
  }
  const size = Math.max(maxX - minX, maxY - minY, 1) + 1;
  const root = { x: minX, y: minY, size, mass: 0, centerX: 0, centerY: 0, node: null, children: null };
  const insertIntoChild = (cell, node, depth) => {
    const half = cell.size / 2;
    const column = node.x >= cell.x + half ? 1 : 0;
    const row = node.y >= cell.y + half ? 1 : 0;
    insert(cell.children[row * 2 + column], node, depth + 1);
  };
  const insert = (cell, node, depth) => {
    cell.centerX = (cell.centerX * cell.mass + node.x) / (cell.mass + 1);
    cell.centerY = (cell.centerY * cell.mass + node.y) / (cell.mass + 1);
    cell.mass += 1;
    if (!cell.children && !cell.node) {
      cell.node = node;
      return;
    }
    if (depth > 40) return;
    if (!cell.children) {
      const half = cell.size / 2;
      cell.children = [0, 1, 2, 3].map((index) => ({
        x: cell.x + (index % 2) * half,
        y: cell.y + Math.floor(index / 2) * half,
        size: half,
        mass: 0,
        centerX: 0,
        centerY: 0,
        node: null,
        children: null,
      }));
      const previous = cell.node;
      cell.node = null;
      insertIntoChild(cell, previous, depth);
    }
    insertIntoChild(cell, node, depth);
  };
  for (const node of nodes) {
    insert(root, node, 0);
  }
  return root;
}

function createSimulation(nodes, edges) {
  const simulation = { alpha: 1, nodes, edges };
  const repulsion = 260;
  const springLength = 44;
  const springStrength = 0.06;
  const gravity = 0.035;
  const theta = 0.8;

  const repel = (cell, node) => {
    if (!cell || cell.mass === 0 || cell.node === node) return;
    const dx = cell.centerX - node.x;
    const dy = cell.centerY - node.y;
    const distanceSquared = dx * dx + dy * dy + 0.01;
    if (cell.node || (cell.size * cell.size) / distanceSquared < theta * theta) {
      const force = (repulsion * cell.mass * simulation.alpha) / distanceSquared;
      node.vx -= dx * force;
      node.vy -= dy * force;
      return;
    }
    for (const child of cell.children || []) {
      repel(child, node);
    }
  };

  simulation.tick = () => {
    if (simulation.alpha < 0.005) return false;
    const tree = buildQuadtree(nodes);
    for (const node of nodes) {
      repel(tree, node);
      node.vx -= node.x * gravity * simulation.alpha;
      node.vy -= node.y * gravity * simulation.alpha;
    }
    for (const edge of edges) {
      const dx = edge.target.x - edge.source.x;
      const dy = edge.target.y - edge.source.y;
      const distance = Math.sqrt(dx * dx + dy * dy) || 1;
      const force = ((distance - springLength) / distance) * springStrength * simulation.alpha;
      edge.source.vx += dx * force;
      edge.source.vy += dy * force;
      edge.target.vx -= dx * force;
      edge.target.vy -= dy * force;
    }
    for (const node of nodes) {
      if (node.pinned) {
        node.vx = 0;
        node.vy = 0;
        continue;
      }
      node.vx *= 0.6;
      node.vy *= 0.6;
      node.x += Math.max(-30, Math.min(30, node.vx));
      node.y += Math.max(-30, Math.min(30, node.vy));
    }
    simulation.alpha *= 0.985;
    return true;
  };
  simulation.reheat = (to) => {
    simulation.alpha = Math.max(simulation.alpha, to || 0.3);
  };
  return simulation;
}

export function neighbourhood(focusId, edges, depth) {
  const adjacent = new Map();
  for (const edge of edges) {
    for (const [from, to] of [
      [edge.source, edge.target],
      [edge.target, edge.source],
    ]) {
      if (!adjacent.has(from)) adjacent.set(from, new Set());
      adjacent.get(from).add(to);
    }
  }
  const reached = new Set([focusId]);
  let frontier = [focusId];
  for (let step = 0; step < depth; step++) {
    const next = [];
    for (const id of frontier) {
      for (const neighbour of adjacent.get(id) || []) {
        if (!reached.has(neighbour)) {
          reached.add(neighbour);
          next.push(neighbour);
        }
      }
    }
    frontier = next;
  }
  return reached;
}

export function graphCanvas(graph, options = {}) {
  const canvas = el("canvas", {
    class: "graph-canvas",
    role: "img",
    "aria-label": `Knowledge graph: ${graph.nodes.length} entries, ${graph.edges.length} links`,
  });
  const tooltip = el("div", { class: "graph-tooltip", hidden: true });
  const frame = el("div", { class: options.compact ? "graph-frame compact" : "graph-frame" }, canvas, tooltip);
  const filterFn = options.filter || (() => "");

  const colorOf = (node) => (node.missing ? null : typeColor(node.entry_type, options.typeOrder || []));

  const byId = new Map();
  const nodes = graph.nodes.map((node, index) => {
    const angle = index * 2.399963;
    const radius = 12 * Math.sqrt(index + 1);
    const simulated = {
      ...node,
      x: Math.cos(angle) * radius,
      y: Math.sin(angle) * radius,
      vx: 0,
      vy: 0,
      degree: 0,
      neighbours: new Set(),
    };
    byId.set(node.id, simulated);
    return simulated;
  });
  const edges = [];
  for (const edge of graph.edges) {
    const source = byId.get(edge.source);
    const target = byId.get(edge.target);
    if (source && target) {
      edges.push({ source, target });
      source.degree += 1;
      target.degree += 1;
      source.neighbours.add(target);
      target.neighbours.add(source);
    }
  }
  const radiusOf = (node) => 4 + Math.sqrt(node.degree) * 1.9;
  const simulation = createSimulation(nodes, edges);

  const view = { scale: 1, x: 0, y: 0 };
  let hovered = null;
  let dragging = null;
  let panning = null;
  let moved = false;
  let width = 0;
  let height = 0;
  let needsDraw = true;

  const resize = () => {
    const ratio = window.devicePixelRatio || 1;
    width = frame.clientWidth;
    height = frame.clientHeight;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    canvas.getContext("2d").setTransform(ratio, 0, 0, ratio, 0, 0);
    needsDraw = true;
  };
  const toWorld = (clientX, clientY) => {
    const bounds = canvas.getBoundingClientRect();
    return {
      x: (clientX - bounds.left - width / 2 - view.x) / view.scale,
      y: (clientY - bounds.top - height / 2 - view.y) / view.scale,
    };
  };
  const nodeAt = (clientX, clientY) => {
    const point = toWorld(clientX, clientY);
    let best = null;
    let bestDistance = Infinity;
    for (const node of nodes) {
      const dx = node.x - point.x;
      const dy = node.y - point.y;
      const distance = Math.sqrt(dx * dx + dy * dy);
      const reach = radiusOf(node) + 4 / view.scale;
      if (distance < reach && distance < bestDistance) {
        best = node;
        bestDistance = distance;
      }
    }
    return best;
  };
  const isMatch = (node) => {
    const filter = filterFn();
    if (!filter) return true;
    return `${node.title || ""} ${node.id}`.toLowerCase().includes(filter);
  };

  const draw = () => {
    const context = canvas.getContext("2d");
    const text = themeColor("--text", "#1e1d1a");
    const muted = themeColor("--text-muted", "#656056");
    const border = themeColor("--border", "#ccc");
    const accent = themeColor("--accent", "#4353a8");
    const background = themeColor("--surface", "#fff");
    context.clearRect(0, 0, width, height);
    context.save();
    context.translate(width / 2 + view.x, height / 2 + view.y);
    context.scale(view.scale, view.scale);

    const lit = hovered ? new Set([hovered, ...hovered.neighbours]) : null;
    const filtered = Boolean(filterFn());
    const dimmed = (node) => (lit && !lit.has(node)) || (filtered && !isMatch(node));

    context.lineWidth = 1 / view.scale;
    for (const edge of edges) {
      const highlighted = hovered && (edge.source === hovered || edge.target === hovered);
      context.globalAlpha = highlighted ? 0.9 : lit || filtered ? 0.08 : 0.35;
      context.strokeStyle = highlighted ? accent : border;
      context.beginPath();
      context.moveTo(edge.source.x, edge.source.y);
      context.lineTo(edge.target.x, edge.target.y);
      context.stroke();
    }

    for (const node of nodes) {
      const radius = radiusOf(node);
      context.globalAlpha = dimmed(node) ? 0.15 : 1;
      context.beginPath();
      context.arc(node.x, node.y, radius, 0, Math.PI * 2);
      const color = colorOf(node);
      if (color) {
        context.fillStyle = color;
        context.fill();
      } else {
        context.fillStyle = background;
        context.fill();
        context.strokeStyle = muted;
        context.setLineDash([2 / view.scale, 2 / view.scale]);
        context.stroke();
        context.setLineDash([]);
      }
      if (node === hovered || node.id === options.focusId) {
        context.lineWidth = 2.5 / view.scale;
        context.strokeStyle = accent;
        context.stroke();
        context.lineWidth = 1 / view.scale;
      }
    }

    const fontSize = 11 / view.scale;
    context.font = `${fontSize}px ${themeColor("--font-body", "sans-serif")}`;
    context.textAlign = "center";
    context.textBaseline = "top";
    for (const node of nodes) {
      const always = lit ? lit.has(node) : filtered ? isMatch(node) : node.id === options.focusId;
      if (!always && view.scale < 1.25 && node.degree < 5) continue;
      if (dimmed(node) && !always) continue;
      const label = node.title || node.id;
      context.globalAlpha = node.missing ? 0.7 : 1;
      context.fillStyle = node.missing ? muted : text;
      context.fillText(label.length > 38 ? `${label.slice(0, 37)}…` : label, node.x, node.y + radiusOf(node) + 2 / view.scale);
    }
    context.restore();
  };

  const fit = () => {
    if (!nodes.length || !width) return;
    const shown = options.focusId && byId.has(options.focusId) ? [byId.get(options.focusId), ...byId.get(options.focusId).neighbours] : nodes;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const node of shown) {
      minX = Math.min(minX, node.x);
      minY = Math.min(minY, node.y);
      maxX = Math.max(maxX, node.x);
      maxY = Math.max(maxY, node.y);
    }
    const spanX = Math.max(maxX - minX, 60);
    const spanY = Math.max(maxY - minY, 60);
    view.scale = Math.max(0.1, Math.min(3, Math.min(width / spanX, height / spanY) * 0.82));
    view.x = (-(minX + maxX) / 2) * view.scale;
    view.y = (-(minY + maxY) / 2) * view.scale;
    needsDraw = true;
  };

  for (let step = 0; step < 120 && simulation.tick(); step++) {
    // warm-up
  }
  let fitted = false;
  let framesUnplaced = 0;
  const frameLoop = () => {
    if (!canvas.isConnected) {
      framesUnplaced += 1;
      if (fitted || framesUnplaced > 300) return;
    } else if (!fitted && frame.clientWidth) {
      resize();
      fit();
      fitted = true;
    }
    if (simulation.tick()) needsDraw = true;
    if (needsDraw && width) {
      draw();
      needsDraw = false;
    }
    requestAnimationFrame(frameLoop);
  };
  requestAnimationFrame(frameLoop);
  new ResizeObserver(() => {
    resize();
    if (!fitted) fit();
  }).observe(frame);

  const showTooltip = (node, clientX, clientY) => {
    if (!node) {
      tooltip.hidden = true;
      return;
    }
    const bounds = frame.getBoundingClientRect();
    setChildren(
      tooltip,
      el("strong", null, node.title || node.id),
      el("div", { class: "hint" }, node.missing ? "Not written yet" : `${node.entry_type} · ${node.degree} link${node.degree === 1 ? "" : "s"}`),
    );
    tooltip.hidden = false;
    tooltip.style.setProperty("--x", `${Math.round(clientX - bounds.left + 12)}px`);
    tooltip.style.setProperty("--y", `${Math.round(clientY - bounds.top + 12)}px`);
  };

  canvas.addEventListener("pointerdown", (event) => {
    canvas.setPointerCapture(event.pointerId);
    moved = false;
    const node = nodeAt(event.clientX, event.clientY);
    if (node) {
      dragging = node;
      node.pinned = true;
      simulation.reheat(0.3);
    } else {
      panning = { x: event.clientX - view.x, y: event.clientY - view.y };
    }
  });
  canvas.addEventListener("pointermove", (event) => {
    if (dragging) {
      const point = toWorld(event.clientX, event.clientY);
      dragging.x = point.x;
      dragging.y = point.y;
      moved = true;
      simulation.reheat(0.2);
      needsDraw = true;
      return;
    }
    if (panning) {
      view.x = event.clientX - panning.x;
      view.y = event.clientY - panning.y;
      moved = true;
      needsDraw = true;
      return;
    }
    const node = nodeAt(event.clientX, event.clientY);
    if (node !== hovered) {
      hovered = node;
      canvas.classList.toggle("pointing", Boolean(node && !node.missing));
      needsDraw = true;
    }
    showTooltip(node, event.clientX, event.clientY);
  });
  canvas.addEventListener("pointerup", (event) => {
    const node = dragging;
    if (dragging) {
      dragging.pinned = false;
      dragging = null;
    }
    panning = null;
    if (!moved && node && !node.missing) {
      if (options.onOpen) {
        options.onOpen(node.id);
      } else {
        navigate(entryHref(node.id));
      }
    }
    if (!moved && !node) {
      hovered = nodeAt(event.clientX, event.clientY);
      needsDraw = true;
    }
  });
  canvas.addEventListener("pointerleave", () => {
    hovered = null;
    tooltip.hidden = true;
    needsDraw = true;
  });

  const zoomAt = (factor, clientX, clientY) => {
    const bounds = canvas.getBoundingClientRect();
    const anchorX = clientX - bounds.left - width / 2;
    const anchorY = clientY - bounds.top - height / 2;
    const scale = Math.max(0.05, Math.min(8, view.scale * factor));
    const applied = scale / view.scale;
    view.x = anchorX - (anchorX - view.x) * applied;
    view.y = anchorY - (anchorY - view.y) * applied;
    view.scale = scale;
    needsDraw = true;
  };
  canvas.addEventListener(
    "wheel",
    (event) => {
      event.preventDefault();
      zoomAt(Math.exp(-event.deltaY * 0.0015), event.clientX, event.clientY);
    },
    { passive: false },
  );

  const centre = () => {
    const bounds = canvas.getBoundingClientRect();
    return [bounds.left + bounds.width / 2, bounds.top + bounds.height / 2];
  };
  const controls = el(
    "div",
    { class: "graph-controls" },
    el("button", { type: "button", class: "small", title: "Zoom in", onclick: () => zoomAt(1.3, ...centre()) }, "+"),
    el("button", { type: "button", class: "small", title: "Zoom out", onclick: () => zoomAt(1 / 1.3, ...centre()) }, "−"),
    el("button", { type: "button", class: "small", onclick: fit }, "Fit"),
    el(
      "button",
      {
        type: "button",
        class: "small",
        onclick: () => {
          simulation.reheat(1);
          needsDraw = true;
        },
      },
      "Shake",
    ),
  );

  return {
    frame,
    controls,
    redraw: () => {
      needsDraw = true;
    },
  };
}

export async function graphBrowserPanel({ searchText = "", includeArchived = false, focusId = "" } = {}) {
  let depth = "1";
  let hideOrphans = false;
  let hideMissing = false;
  const hiddenTypes = new Set();

  const graph = await api("GET", `/v1/graph${includeArchived ? "?include_archived=true" : ""}`);
  const typeOrder = entryTypes().map((d) => d.name);
  const host = el("div", { class: "stack-sm" });

  const renderCanvas = () => {
    let nodes = graph.nodes.filter((n) => (n.missing ? !hideMissing : !hiddenTypes.has(n.entry_type)));
    let kept = new Set(nodes.map((n) => n.id));
    let edges = graph.edges.filter((e) => kept.has(e.source) && kept.has(e.target));
    const focusDepth = focusId && depth !== "all" ? Number(depth) || 1 : null;
    if (focusDepth) {
      const near = neighbourhood(focusId, edges, focusDepth);
      nodes = nodes.filter((n) => near.has(n.id));
      kept = new Set(nodes.map((n) => n.id));
      edges = edges.filter((e) => kept.has(e.source) && kept.has(e.target));
    }
    if (hideOrphans) {
      const linked = new Set(edges.flatMap((e) => [e.source, e.target]));
      nodes = nodes.filter((n) => linked.has(n.id) || n.id === focusId);
    }

    const drawn = nodes.length
      ? graphCanvas({ nodes, edges }, { typeOrder, focusId, filter: () => searchText.trim().toLowerCase() })
      : null;

    const presentTypes = [...new Set(graph.nodes.filter((n) => !n.missing).map((n) => n.entry_type))];
    const legend = el(
      "div",
      { class: "graph-legend", "aria-label": "Entry types" },
      presentTypes.map((name) => {
        const hidden = hiddenTypes.has(name);
        const swatch = swatchDot(typeColor(name, typeOrder));
        return el(
          "button",
          {
            type: "button",
            class: hidden ? "small legend-off" : "small",
            "aria-pressed": String(!hidden),
            onclick: () => {
              if (hidden) hiddenTypes.delete(name);
              else hiddenTypes.add(name);
              renderCanvas();
            },
          },
          swatch,
          name,
        );
      }),
    );

    const summary = `${nodes.length} of ${graph.nodes.length} entries · ${edges.length} links`;
    const focusNode = focusId ? graph.nodes.find((n) => n.id === focusId) : null;
    const depthSel = select(LOCAL_DEPTHS, depth, { "aria-label": "Local depth" });
    depthSel.addEventListener("change", () => {
      depth = depthSel.value;
      renderCanvas();
    });
    const orphansBox = checkbox("Show orphans", !hideOrphans);
    orphansBox.input.addEventListener("change", () => {
      hideOrphans = !orphansBox.input.checked;
      renderCanvas();
    });
    const missingBox = checkbox("Show missing links", !hideMissing);
    missingBox.input.addEventListener("change", () => {
      hideMissing = !missingBox.input.checked;
      renderCanvas();
    });

    setChildren(
      host,
      graph.truncated ? notice("warning", "Graph truncated for size; some entries are omitted.") : null,
      el(
        "div",
        { class: "row-inline between" },
        legend,
        el("div", { class: "actions" }, orphansBox.label, missingBox.label),
      ),
      focusNode
        ? el("div", { class: "row-inline" }, el("span", null, "Around ", entryLink(focusNode.id, focusNode.title || focusNode.id), ":"), depthSel)
        : null,
      drawn
        ? el(
            "div",
            { class: "graph-panel" },
            drawn.frame,
            el("div", { class: "graph-toolbar" }, el("span", { class: "hint" }, summary), drawn.controls),
          )
        : emptyState("Nothing to draw", "No entries match the current graph filters."),
    );
  };

  renderCanvas();
  return {
    element: host,
    updateSearch: (text) => {
      searchText = text;
      renderCanvas();
    },
  };
}
