// Mnemosyne web UI: the knowledge graph. Entries are nodes and wikilinks are
// edges, laid out by a small force simulation (Barnes-Hut repulsion, springs
// along links, a pull to the centre) and drawn on a canvas. Loaded after
// app.js, whose helpers it uses; registers itself as the `graph` view.

/** Colours for entry types, in the order the server lists the types. */
const GRAPH_PALETTE = ["#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7", "#9c755f", "#86bcb6"];
/** Beyond this many links from the focused entry, nodes are left out of a local graph. */
const LOCAL_DEPTHS = [["1", "1 link away"], ["2", "2 links away"], ["3", "3 links away"], ["all", "Whole graph"]];

/** The colour of an entry type: by its place in the server's list, else by its name. */
function typeColor(name, typeOrder) {
  let index = typeOrder.indexOf(name);
  if (index < 0) {
    index = [...name].reduce((sum, character) => sum + character.charCodeAt(0), 0);
  }
  return GRAPH_PALETTE[index % GRAPH_PALETTE.length];
}

function themeColor(name, fallback) {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

/** A Barnes-Hut quadtree over the nodes, for repulsion in O(n log n). */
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
  const insert = (cell, node, depth) => {
    cell.centerX = (cell.centerX * cell.mass + node.x) / (cell.mass + 1);
    cell.centerY = (cell.centerY * cell.mass + node.y) / (cell.mass + 1);
    cell.mass += 1;
    if (!cell.children && !cell.node) {
      cell.node = node;
      return;
    }
    if (depth > 40) {
      return;
    }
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
  const insertIntoChild = (cell, node, depth) => {
    const half = cell.size / 2;
    const column = node.x >= cell.x + half ? 1 : 0;
    const row = node.y >= cell.y + half ? 1 : 0;
    insert(cell.children[row * 2 + column], node, depth + 1);
  };
  for (const node of nodes) {
    insert(root, node, 0);
  }
  return root;
}

/** The simulation: positions settle as `alpha` cools; dragging reheats it. */
function createSimulation(nodes, edges) {
  const simulation = { alpha: 1, nodes, edges };
  const repulsion = 260;
  const springLength = 40;
  const springStrength = 0.06;
  const gravity = 0.035;
  const theta = 0.8;

  const repel = (cell, node) => {
    if (!cell || cell.mass === 0 || cell.node === node) {
      return;
    }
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
    if (simulation.alpha < 0.005) {
      return false;
    }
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

/** Nodes within `depth` links of `focusId` (links count both ways). */
function neighbourhood(focusId, edges, depth) {
  const adjacent = new Map();
  for (const edge of edges) {
    for (const [from, to] of [
      [edge.source, edge.target],
      [edge.target, edge.source],
    ]) {
      if (!adjacent.has(from)) {
        adjacent.set(from, new Set());
      }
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

/** Draws and animates one graph on a canvas; returns the canvas and controls. */
function graphCanvas(graph, options) {
  const canvas = element("canvas", { class: "graph-canvas", role: "img", "aria-label": `Knowledge graph: ${graph.nodes.length} entries, ${graph.edges.length} links` });
  const tooltip = element("div", { class: "graph-tooltip", hidden: true });
  const frame = element("div", { class: "graph-frame" }, canvas, tooltip);

  const colorOf = (node) => (node.missing ? null : typeColor(node.entry_type, options.typeOrder));

  // Simulation nodes start on a spiral so the layout unfolds evenly.
  const byId = new Map();
  const nodes = graph.nodes.map((node, index) => {
    const angle = index * 2.399963;
    const radius = 12 * Math.sqrt(index + 1);
    const simulated = { ...node, x: Math.cos(angle) * radius, y: Math.sin(angle) * radius, vx: 0, vy: 0, degree: 0, neighbours: new Set() };
    byId.set(node.id, simulated);
    return simulated;
  });
  const edges = [];
  for (const edge of graph.edges) {
    const source = byId.get(edge.source);
    const target = byId.get(edge.target);
    if (source && target) {
      edges.push({ source, target, merged: edge.kind === "merged_into" });
      source.degree += 1;
      target.degree += 1;
      source.neighbours.add(target);
      target.neighbours.add(source);
    }
  }
  const radiusOf = (node) => 3.5 + Math.sqrt(node.degree) * 1.8;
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
    const filter = options.filter();
    if (!filter) {
      return true;
    }
    return `${node.title || ""} ${node.path}`.toLowerCase().includes(filter);
  };

  const draw = () => {
    const context = canvas.getContext("2d");
    const text = themeColor("--text", "#222");
    const muted = themeColor("--text-muted", "#777");
    const border = themeColor("--border", "#ccc");
    const accent = themeColor("--accent", "#2f5d50");
    const background = themeColor("--surface", "#fff");
    context.clearRect(0, 0, width, height);
    context.save();
    context.translate(width / 2 + view.x, height / 2 + view.y);
    context.scale(view.scale, view.scale);

    const lit = hovered ? new Set([hovered, ...hovered.neighbours]) : null;
    const filtered = Boolean(options.filter());
    const dimmed = (node) => (lit && !lit.has(node)) || (filtered && !isMatch(node));

    context.lineWidth = 1 / view.scale;
    for (const edge of edges) {
      const highlighted = hovered && (edge.source === hovered || edge.target === hovered);
      context.globalAlpha = highlighted ? 0.9 : lit || filtered ? 0.08 : 0.35;
      context.strokeStyle = highlighted ? accent : border;
      context.setLineDash(edge.merged ? [4 / view.scale, 4 / view.scale] : []);
      context.beginPath();
      context.moveTo(edge.source.x, edge.source.y);
      context.lineTo(edge.target.x, edge.target.y);
      context.stroke();
    }
    context.setLineDash([]);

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

    // Labels appear as you zoom in, and always for what you point at.
    const fontSize = 11 / view.scale;
    context.font = `${fontSize}px ${themeColor("--font-body", "sans-serif")}`;
    context.textAlign = "center";
    context.textBaseline = "top";
    for (const node of nodes) {
      const always = lit ? lit.has(node) : filtered ? isMatch(node) : node.id === options.focusId;
      if (!always && view.scale < 1.3 && node.degree < 6) {
        continue;
      }
      if (dimmed(node) && !always) {
        continue;
      }
      const label = node.title || node.path.replace(/\.md$/, "").split("/").pop();
      context.globalAlpha = node.missing ? 0.7 : 1;
      context.fillStyle = node.missing ? muted : text;
      context.fillText(label.length > 40 ? `${label.slice(0, 39)}…` : label, node.x, node.y + radiusOf(node) + 2 / view.scale);
    }
    context.restore();
  };

  const fit = () => {
    if (!nodes.length || !width) {
      return;
    }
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
    view.scale = Math.max(0.1, Math.min(3, Math.min(width / spanX, height / spanY) * 0.85));
    view.x = (-(minX + maxX) / 2) * view.scale;
    view.y = (-(minY + maxY) / 2) * view.scale;
    needsDraw = true;
  };

  // Let the layout settle a little before the first picture, then fit it.
  for (let step = 0; step < 120 && simulation.tick(); step++) {
    // warm-up
  }
  let fitted = false;
  let framesUnplaced = 0;
  // Runs until the view leaves the page (or never reaches it).
  const frameLoop = () => {
    if (!canvas.isConnected) {
      framesUnplaced += 1;
      if (fitted || framesUnplaced > 300) {
        return;
      }
    } else if (!fitted && frame.clientWidth) {
      resize();
      fit();
      fitted = true;
    }
    if (simulation.tick()) {
      needsDraw = true;
    }
    if (needsDraw && width) {
      draw();
      needsDraw = false;
    }
    requestAnimationFrame(frameLoop);
  };
  requestAnimationFrame(frameLoop);
  new ResizeObserver(() => {
    resize();
    if (!fitted) {
      fit();
    }
  }).observe(frame);

  const showTooltip = (node, clientX, clientY) => {
    if (!node) {
      tooltip.hidden = true;
      return;
    }
    const bounds = frame.getBoundingClientRect();
    tooltip.replaceChildren(
      element("strong", null, node.title || node.path),
      element("div", { class: "hint" }, node.missing ? `${node.space_id}: not written yet` : `${node.entry_type} · ${node.space_id}:${node.path}`),
      element("div", { class: "hint" }, `${node.degree} link${node.degree === 1 ? "" : "s"}`),
    );
    tooltip.hidden = false;
    // Placed through CSS custom properties (the CSP forbids style attributes).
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
      navigate(entryHref(node.space_id, node.path));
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
  const controls = element(
    "div",
    { class: "graph-controls" },
    element("button", { type: "button", class: "small", title: "Zoom in", onclick: () => zoomAt(1.3, ...centre()) }, "+"),
    element("button", { type: "button", class: "small", title: "Zoom out", onclick: () => zoomAt(1 / 1.3, ...centre()) }, "−"),
    element("button", { type: "button", class: "small", onclick: fit }, "Fit"),
    element(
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

async function graphView(route) {
  const spaces = spacesAllowing("read");
  const space = route.query.get("space") || "";
  const focusId = route.query.get("focus") || "";
  const depth = route.query.get("depth") || "1";
  const showInbox = route.query.has("inbox");
  const showArchived = route.query.has("archived");
  const hideOrphans = route.query.has("no_orphans");
  const hideMissing = route.query.has("no_missing");
  const hiddenTypes = new Set((route.query.get("hide") || "").split(",").filter(Boolean));

  const spaceSelect = select(spaceOptions(spaces, true), space, { "aria-label": "Space" });
  const depthSelect = select(LOCAL_DEPTHS, depth, { "aria-label": "Depth" });
  const filterInput = element("input", { type: "search", placeholder: "Highlight titles…", "aria-label": "Highlight" });
  const inbox = checkbox("Inbox", showInbox);
  const archived = checkbox("Archived", showArchived);
  const orphans = checkbox("Orphans", !hideOrphans);
  const missing = checkbox("Missing links", !hideMissing);
  const apply = (changes) => {
    const parameters = {
      space: spaceSelect.value,
      focus: focusId,
      depth: focusId && depthSelect.value !== "1" ? depthSelect.value : "",
      inbox: inbox.input.checked,
      archived: archived.input.checked,
      no_orphans: !orphans.input.checked,
      no_missing: !missing.input.checked,
      hide: [...hiddenTypes].join(","),
      ...changes,
    };
    navigate(routeHref("graph", parameters));
  };
  for (const control of [spaceSelect, depthSelect, inbox.input, archived.input, orphans.input, missing.input]) {
    control.addEventListener("change", () => apply({}));
  }

  const query = new URLSearchParams();
  if (space) {
    query.set("spaces", space);
  }
  if (showInbox) {
    query.set("include_inbox", "true");
  }
  if (showArchived) {
    query.set("include_archived", "true");
  }
  const graph = await api("GET", `/v1/graph?${query}`);

  // Narrow what is drawn: types switched off, missing links, a local graph, orphans.
  let nodes = graph.nodes.filter((node) => (node.missing ? !hideMissing : !hiddenTypes.has(node.entry_type)));
  let kept = new Set(nodes.map((node) => node.id));
  let edges = graph.edges.filter((edge) => kept.has(edge.source) && kept.has(edge.target));
  const focusDepth = focusId && depth !== "all" ? Number(depth) || 1 : null;
  if (focusDepth) {
    const near = neighbourhood(focusId, edges, focusDepth);
    nodes = nodes.filter((node) => near.has(node.id));
    kept = new Set(nodes.map((node) => node.id));
    edges = edges.filter((edge) => kept.has(edge.source) && kept.has(edge.target));
  }
  if (hideOrphans) {
    const linked = new Set(edges.flatMap((edge) => [edge.source, edge.target]));
    nodes = nodes.filter((node) => linked.has(node.id) || node.id === focusId);
  }

  const typeOrder = entryTypes().map((definition) => definition.name);
  const drawn = nodes.length
    ? graphCanvas({ nodes, edges }, { typeOrder, focusId, filter: () => filterInput.value.trim().toLowerCase() })
    : null;
  if (drawn) {
    filterInput.addEventListener("input", drawn.redraw);
  }

  const presentTypes = [...new Set(graph.nodes.filter((node) => !node.missing).map((node) => node.entry_type))];
  const legend = element(
    "div",
    { class: "graph-legend", "aria-label": "Entry types" },
    presentTypes.map((name) => {
      const hidden = hiddenTypes.has(name);
      const swatch = element("span", { class: "graph-swatch" });
      swatch.style.setProperty("--swatch", typeColor(name, typeOrder));
      return element(
        "button",
        {
          type: "button",
          class: hidden ? "small legend-off" : "small",
          "aria-pressed": String(!hidden),
          title: hidden ? `Show ${name}` : `Hide ${name}`,
          onclick: () => {
            const next = new Set(hiddenTypes);
            if (hidden) {
              next.delete(name);
            } else {
              next.add(name);
            }
            apply({ hide: [...next].join(",") });
          },
        },
        swatch,
        name,
      );
    }),
  );

  const focusNode = focusId ? graph.nodes.find((node) => node.id === focusId) : null;
  const summary = `${nodes.length} of ${graph.nodes.length} entries, ${edges.length} links`;
  return element(
    "div",
    { class: "graph-view" },
    viewHeader("Graph", "Entries and the wikilinks between them. Drag to move, scroll to zoom, click an entry to open it."),
    element(
      "div",
      { class: "filters" },
      spaces.length > 1 ? spaceSelect : null,
      element("div", { class: "grow" }, filterInput),
      inbox.label,
      archived.label,
      orphans.label,
      missing.label,
    ),
    focusNode
      ? element(
          "div",
          { class: "filters" },
          element("span", null, "Around ", entryLink(focusNode.space_id, focusNode.path, focusNode.title || focusNode.path), ":"),
          depthSelect,
          element("a", { href: routeHref("graph", { space }) }, "Show the whole graph"),
        )
      : null,
    graph.truncated ? notice("warning", "The graph is too large to draw whole; pick a space to see all of it.") : null,
    legend,
    drawn
      ? element("div", { class: "graph-panel" }, drawn.frame, element("div", { class: "graph-toolbar" }, element("span", { class: "hint" }, summary), drawn.controls))
      : emptyState(graph.nodes.length ? "Nothing to draw with these filters." : "No entries yet. Accepted entries and their [[wikilinks]] appear here."),
  );
}

VIEWS.graph = graphView;
