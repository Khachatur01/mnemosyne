// Mnemosyne v2 web UI shared core: state, storage, theme, API client,
// safe DOM builders, SVG icons, modals, toasts, Markdown + citation renderer,
// and formatters. All text is inserted exclusively as DOM text nodes.

export const TOKEN_KEY = "mnemosyne.token";
export const THEME_KEY = "mnemosyne.theme";
export const MAX_LEAD_DAYS = 8;
export const MAX_CONVERSATION_TURNS = 60;
export const PAGE_SIZE = 25;
export const MAX_PAGE_OFFSET = 10000;
export const MAX_FILE_BYTES = 25 * 1024 * 1024;
export const AUDIO_FILE_NAME = /\.(ogg|oga|opus|mp3|m4a|wav|webm|flac|aac|mp4)$/i;

export const ATTRIBUTIONS = {
  "stated-by-owner": "stated by owner",
  "stated-by-other": "stated by someone else",
  "ai-inferred": "inferred by AI",
};

export const SQLITE_RESERVED = new Set([
  "abort", "action", "add", "after", "all", "alter", "always", "analyze", "and", "as", "asc",
  "attach", "autoincrement", "before", "begin", "between", "by", "cascade", "case", "cast",
  "check", "collate", "column", "commit", "conflict", "constraint", "create", "cross",
  "current", "current_date", "current_time", "current_timestamp", "database", "default",
  "deferrable", "deferred", "delete", "desc", "detach", "distinct", "do", "drop", "each",
  "else", "end", "escape", "except", "exclude", "exclusive", "exists", "explain", "fail",
  "filter", "first", "following", "for", "foreign", "from", "full", "generated", "glob",
  "group", "groups", "having", "if", "ignore", "immediate", "in", "index", "indexed",
  "initially", "inner", "insert", "instead", "intersect", "into", "is", "isnull", "join",
  "key", "last", "left", "like", "limit", "match", "materialized", "natural", "no", "not",
  "nothing", "notnull", "null", "nulls", "of", "offset", "on", "or", "order", "others",
  "outer", "over", "partition", "plan", "pragma", "preceding", "primary", "query", "raise",
  "range", "recursive", "references", "regexp", "reindex", "release", "rename", "replace",
  "restrict", "returning", "right", "rollback", "row", "rows", "savepoint", "select", "set",
  "table", "temp", "temporary", "then", "ties", "to", "transaction", "trigger", "unbounded",
  "union", "unique", "update", "using", "vacuum", "values", "view", "virtual", "when",
  "where", "window", "with", "without",
]);

export function newConversation() {
  return { turns: [], pending: false, error: null, draft: "", generation: 0, view: null };
}

export const state = {
  token: null,
  session: null,
  flash: null,
  pendingCount: 0,
  serverOnline: true,
  renderGeneration: 0,
  conversation: newConversation(),
  render: () => {},
  refreshBadge: () => {},
};

// ---------------------------------------------------------------------------
// Storage & Theme

export function readStoredToken() {
  try {
    return sessionStorage.getItem(TOKEN_KEY) || localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

export function storeToken(token, keepSignedIn) {
  try {
    sessionStorage.setItem(TOKEN_KEY, token);
    if (keepSignedIn) {
      localStorage.setItem(TOKEN_KEY, token);
    } else {
      localStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // Storage unavailable.
  }
}

export function forgetToken() {
  try {
    sessionStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing stored.
  }
}

export function currentThemePref() {
  try {
    const val = localStorage.getItem(THEME_KEY);
    return val === "light" || val === "dark" ? val : "auto";
  } catch {
    return "auto";
  }
}

export function applyTheme(pref) {
  if (pref === "light" || pref === "dark") {
    document.documentElement.setAttribute("data-theme", pref);
  } else {
    document.documentElement.removeAttribute("data-theme");
  }
  try {
    if (pref === "auto") {
      localStorage.removeItem(THEME_KEY);
    } else {
      localStorage.setItem(THEME_KEY, pref);
    }
  } catch {
    // Ignore storage error.
  }
}

export function cycleTheme() {
  const order = ["auto", "light", "dark"];
  const next = order[(order.indexOf(currentThemePref()) + 1) % order.length];
  applyTheme(next);
  return next;
}

// ---------------------------------------------------------------------------
// Safe DOM Builders & SVG Icons

const PROPERTY_ATTRIBUTES = new Set([
  "value",
  "checked",
  "disabled",
  "selected",
  "required",
  "multiple",
  "hidden",
  "autofocus",
  "readOnly",
]);

function appendChildren(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) {
      continue;
    }
    parent.append(child instanceof Node ? child : String(child));
  }
}

/** Replaces all children of `parent`, flattening arrays and skipping null/undefined/false. */
export function setChildren(parent, ...children) {
  parent.replaceChildren();
  appendChildren(parent, children);
}

/** Builds an element; string children become DOM text nodes. */
export function el(tag, attributes, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes || {})) {
    if (value === undefined || value === null || value === false) {
      continue;
    }
    if (name.startsWith("on") && typeof value === "function") {
      node.addEventListener(name.slice(2), value);
    } else if (name === "class") {
      node.className = value;
    } else if (PROPERTY_ATTRIBUTES.has(name)) {
      node[name] = value;
    } else if (name === "readonly") {
      node.readOnly = Boolean(value);
    } else {
      node.setAttribute(name, value === true ? "" : String(value));
    }
  }
  appendChildren(node, children);
  return node;
}

const SVG_NS = "http://www.w3.org/2000/svg";

const ICON_PATHS = {
  today: [
    ["rect", { x: 3, y: 4, width: 18, height: 18, rx: 3 }],
    ["path", { d: "M16 2v4M8 2v4M3 10h18" }],
  ],
  ask: [
    ["path", { d: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" }],
  ],
  knowledge: [
    ["path", { d: "M4 19.5A2.5 2.5 0 0 1 6.5 17H20" }],
    ["path", { d: "M6.5 2H20v20H6.5A2.5 2.5 0 0 1 4 19.5v-15A2.5 2.5 0 0 1 6.5 2z" }],
  ],
  tables: [
    ["rect", { x: 3, y: 3, width: 18, height: 18, rx: 2 }],
    ["path", { d: "M3 9h18M3 15h18M9 3v18" }],
  ],
  settings: [
    ["circle", { cx: 12, cy: 12, r: 3 }],
    ["path", { d: "M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" }],
  ],
  search: [
    ["circle", { cx: 11, cy: 11, r: 7 }],
    ["path", { d: "M21 21l-4.35-4.35" }],
  ],
  lock: [
    ["rect", { x: 4, y: 11, width: 16, height: 10, rx: 2 }],
    ["path", { d: "M8 11V7a4 4 0 0 1 8 0v4" }],
  ],
  paperclip: [
    ["path", { d: "M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" }],
  ],
  plus: [["path", { d: "M12 5v14M5 12h14" }]],
  sun: [
    ["circle", { cx: 12, cy: 12, r: 4 }],
    ["path", { d: "M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41" }],
  ],
  moon: [["path", { d: "M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" }]],
  check: [["path", { d: "M20 6L9 17l-5-5" }]],
  close: [["path", { d: "M18 6L6 18M6 6l12 12" }]],
  more: [
    ["circle", { cx: 5, cy: 12, r: 1.5 }],
    ["circle", { cx: 12, cy: 12, r: 1.5 }],
    ["circle", { cx: 19, cy: 12, r: 1.5 }],
  ],
  download: [
    ["path", { d: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3" }],
  ],
  upload: [
    ["path", { d: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M17 8l-5-5-5 5M12 3v12" }],
  ],
  graph: [
    ["circle", { cx: 6, cy: 6, r: 2.5 }],
    ["circle", { cx: 18, cy: 7, r: 2.5 }],
    ["circle", { cx: 12, cy: 18, r: 2.5 }],
    ["path", { d: "M8.1 7.3L15.6 7M7.2 8.2L10.8 15.8M16.7 9.2L13.2 15.8" }],
  ],
  list: [
    ["path", { d: "M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" }],
  ],
  duplicates: [
    ["rect", { x: 8, y: 8, width: 12, height: 12, rx: 2 }],
    ["path", { d: "M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2" }],
  ],
};

export function svgIcon(name, size = 16) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("icon");
  for (const [shape, attrs] of ICON_PATHS[name] || []) {
    const node = document.createElementNS(SVG_NS, shape);
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, String(v));
    }
    svg.appendChild(node);
  }
  return svg;
}

export function badge(text, tone, iconName) {
  return el("span", { class: tone ? `badge ${tone}` : "badge" }, iconName ? svgIcon(iconName, 12) : null, text);
}

export function notice(tone, ...children) {
  return el("div", { class: `notice ${tone}`, role: tone === "error" ? "alert" : "status" }, ...children);
}

export function spinnerNotice(text) {
  return notice("info", el("span", { class: "spinner", "aria-hidden": "true" }), text);
}

export function emptyState(title, subtitle) {
  return el(
    "div",
    { class: "empty" },
    el("div", { class: "empty-title" }, title),
    subtitle ? el("div", { class: "hint" }, subtitle) : null,
  );
}

export function labelled(labelText, control, hint) {
  return el("label", null, labelText, hint ? el("span", { class: "hint" }, hint) : null, control);
}

export function checkbox(labelText, checked, attributes) {
  const input = el("input", { type: "checkbox", checked: Boolean(checked), ...attributes });
  return { input, label: el("label", { class: "check" }, input, labelText) };
}

export function select(options, selectedValue, attributes) {
  return el(
    "select",
    attributes,
    options.map(([value, text]) => el("option", { value, selected: value === selectedValue }, text)),
  );
}

export function sectionCard(title, lede, ...children) {
  return el(
    "section",
    { class: "card stack" },
    title ? el("h3", null, title) : null,
    lede ? el("p", { class: "hint" }, lede) : null,
    ...children,
  );
}

export function details(summary, open, ...children) {
  return el("details", { class: "editor", open }, el("summary", null, summary), el("div", { class: "stack" }, ...children));
}

export function viewHeader(title, lede, ...actions) {
  return el(
    "div",
    null,
    el(
      "div",
      { class: "view-header" },
      el("div", { class: "view-header-title" }, el("h2", null, title)),
      actions.length ? el("div", { class: "view-header-actions" }, ...actions) : null,
    ),
    lede ? el("p", { class: "lede" }, lede) : null,
  );
}

export function statusBadge(status) {
  const tone = { active: "success", contested: "danger", stale: "warning", archived: "" }[status];
  return badge(status, tone);
}

export function attributionBadge(attribution) {
  if (!attribution) {
    return null;
  }
  return badge(ATTRIBUTIONS[attribution] || attribution, attribution === "ai-inferred" ? "warning" : "");
}

export function staleBadge(staleAfter) {
  if (staleAfter && daysFromToday(staleAfter) <= 0) {
    return badge(`stale since ${staleAfter}`, "warning");
  }
  return null;
}

export async function busy(button, messageArea, action) {
  if (button) {
    button.disabled = true;
  }
  if (messageArea) {
    setChildren(messageArea);
  }
  try {
    return await action();
  } catch (error) {
    if (messageArea) {
      setChildren(messageArea, errorNotice(error));
    } else {
      toast("error", describeError(error));
    }
    return undefined;
  } finally {
    if (button) {
      button.disabled = false;
    }
  }
}

// ---------------------------------------------------------------------------
// Toasts & Modals

let toastHost = null;

function ensureToastHost() {
  if (!toastHost || !toastHost.isConnected) {
    toastHost = el("div", { class: "toast-region", "aria-live": "polite" });
    document.body.append(toastHost);
  }
  return toastHost;
}

export function toast(tone, message, durationMs = 4200) {
  const host = ensureToastHost();
  const node = el(
    "div",
    { class: `toast ${tone}` },
    el("span", null, message),
    el("button", { type: "button", class: "small icon-btn", "aria-label": "Dismiss", onclick: () => node.remove() }, svgIcon("close", 13)),
  );
  host.append(node);
  if (durationMs > 0) {
    setTimeout(() => node.remove(), durationMs);
  }
  return node;
}

export function setFlash(tone, message) {
  state.flash = { tone, message };
  toast(tone, message);
}

export function takeFlash() {
  const flash = state.flash;
  state.flash = null;
  return flash ? notice(flash.tone, flash.message) : null;
}

const openModals = [];

export function closeAllModals() {
  while (openModals.length) {
    const close = openModals.pop();
    close();
  }
}

export function openModal({ title, body, footer = null, wide = false, onClose = null }) {
  const close = () => {
    backdrop.remove();
    document.removeEventListener("keydown", onKey);
    const idx = openModals.indexOf(close);
    if (idx >= 0) {
      openModals.splice(idx, 1);
    }
    if (onClose) {
      onClose();
    }
  };
  const onKey = (event) => {
    if (event.key === "Escape" && openModals[openModals.length - 1] === close) {
      close();
    }
  };
  const dialog = el(
    "div",
    { class: wide ? "modal-dialog wide" : "modal-dialog", role: "dialog", "aria-modal": "true", "aria-label": title },
    el(
      "div",
      { class: "modal-header" },
      el("h3", null, title),
      el("button", { type: "button", class: "small icon-btn", "aria-label": "Close", onclick: close }, svgIcon("close", 15)),
    ),
    el("div", { class: "modal-body stack" }, body),
    footer ? el("div", { class: "modal-footer" }, footer) : null,
  );
  const backdrop = el(
    "div",
    {
      class: "modal-backdrop",
      onclick: (event) => {
        if (event.target === backdrop) {
          close();
        }
      },
    },
    dialog,
  );
  openModals.push(close);
  document.addEventListener("keydown", onKey);
  document.body.append(backdrop);
  return { close, dialog };
}

export function confirmDialog({ title, message, confirmLabel = "Confirm", tone = "danger" }) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (val) => {
      if (!settled) {
        settled = true;
        modal.close();
        resolve(val);
      }
    };
    const cancelBtn = el("button", { type: "button", onclick: () => finish(false) }, "Cancel");
    const confirmBtn = el("button", { type: "button", class: tone === "danger" ? "danger" : "primary", onclick: () => finish(true) }, confirmLabel);
    const modal = openModal({
      title,
      body: el("p", null, message),
      footer: [cancelBtn, confirmBtn],
      onClose: () => {
        if (!settled) {
          settled = true;
          resolve(false);
        }
      },
    });
    confirmBtn.focus();
  });
}

// ---------------------------------------------------------------------------
// API Client

export class ApiError extends Error {
  constructor(status, code, message) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

export function apiHeaders() {
  const headers = { Accept: "application/json" };
  if (state.token) {
    headers.Authorization = `Bearer ${state.token}`;
  }
  return headers;
}

export async function api(method, path, body) {
  const headers = apiHeaders();
  const init = { method, headers, cache: "no-store", credentials: "omit" };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  return apiSend(path, init);
}

export async function apiUpload(path, file) {
  const headers = apiHeaders();
  headers["Content-Type"] = file.type || "application/octet-stream";
  return apiSend(path, { method: "POST", headers, body: file, cache: "no-store", credentials: "omit" });
}

async function apiSend(path, init) {
  let response;
  try {
    response = await fetch(`api${path}`, init);
    state.serverOnline = true;
  } catch {
    state.serverOnline = false;
    throw new ApiError(0, "network", "Cannot reach the Mnemosyne server.");
  }
  const text = await response.text();
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }
  if (!response.ok) {
    const code = (data && data.code) || "http_error";
    const message = (data && data.error) || `Request failed with HTTP ${response.status}.`;
    if (response.status === 401 && state.session) {
      signOut("Your token is no longer accepted. Sign in again.");
    }
    throw new ApiError(response.status, code, message);
  }
  return data;
}

export async function apiFetchBlob(path) {
  const headers = {};
  if (state.token) {
    headers.Authorization = `Bearer ${state.token}`;
  }
  const response = await fetch(`api${path}`, { headers, cache: "no-store", credentials: "omit" });
  if (!response.ok) {
    throw new ApiError(response.status, "http_error", `Download failed with HTTP ${response.status}.`);
  }
  const blob = await response.blob();
  const contentType = response.headers.get("content-type") || blob.type || "application/octet-stream";
  return { blob, contentType, url: URL.createObjectURL(blob) };
}

export function describeError(error) {
  if (error instanceof ApiError) {
    if (error.status === 503 && error.code === "not_configured") {
      return `Not available on this server: ${error.message}`;
    }
    return error.message;
  }
  return String(error && error.message ? error.message : error);
}

export function errorNotice(error) {
  return notice("error", describeError(error));
}

export function signOut(message) {
  forgetToken();
  state.token = null;
  state.session = null;
  state.conversation = newConversation();
  if (message) {
    state.flash = { tone: "warning", message };
  }
  navigate("#/");
}

// ---------------------------------------------------------------------------
// Routing & Session helpers

export function entryHref(id) {
  return `#/entry/${encodeURIComponent(id)}`;
}

export function entryLink(id, text) {
  return el("a", { href: entryHref(id) }, text || id);
}

export function routeHref(name, parameters) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(parameters || {})) {
    if (value !== undefined && value !== null && value !== "" && value !== false) {
      query.set(key, value === true ? "1" : String(value));
    }
  }
  const queryText = query.toString();
  return `#/${name}${queryText ? `?${queryText}` : ""}`;
}

export function currentRoute() {
  const raw = location.hash.replace(/^#\/?/, "");
  const [pathPart, queryPart] = raw.split("?", 2);
  const segments = pathPart
    .split("/")
    .filter((segment) => segment !== "")
    .map((segment) => {
      try {
        return decodeURIComponent(segment);
      } catch {
        return segment;
      }
    });
  return {
    name: segments[0] || "",
    segments: segments.slice(1),
    query: new URLSearchParams(queryPart || ""),
  };
}

export function navigate(href) {
  if (location.hash === href) {
    state.render();
  } else {
    location.hash = href;
  }
}

export function entryTypes() {
  return (state.session && state.session.entry_types) || [];
}

export function entryTypeSelect(selected, anyText, attributes) {
  const options = entryTypes().map((definition) => [definition.name, definition.name]);
  return select(anyText ? [["", anyText], ...options] : options, selected, attributes);
}

// ---------------------------------------------------------------------------
// Entity Title Resolution Cache & Searchable Picker

const entityTitleCache = new Map();

export function cacheEntityTitle(id, title) {
  if (id && title) {
    entityTitleCache.set(id, title);
  }
}

export function cachedEntityTitle(id) {
  return entityTitleCache.get(id) || null;
}

export async function resolveEntityTitles(ids) {
  const missing = [...new Set(ids)].filter((id) => typeof id === "string" && id.startsWith("ent_") && !entityTitleCache.has(id));
  if (!missing.length) {
    return entityTitleCache;
  }
  const concurrency = 6;
  let cursor = 0;
  const worker = async () => {
    while (cursor < missing.length) {
      const id = missing[cursor++];
      try {
        const entry = await api("GET", `/v1/entries/${encodeURIComponent(id)}`);
        if (entry && entry.title) {
          entityTitleCache.set(id, entry.title);
        }
      } catch {
        entityTitleCache.set(id, id);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.min(concurrency, missing.length) }, worker));
  return entityTitleCache;
}

/**
 * Searchable entity picker with live dropdown suggestions.
 * Holds an `ent_...` value in `input.value` while letting users search by name.
 */
export function entityPicker(initialValue, options = {}) {
  const input = el("input", {
    type: "text",
    class: "path",
    value: initialValue || "",
    placeholder: options.placeholder || "Search entity by name or paste ent_…",
    autocomplete: "off",
    "aria-label": options["aria-label"] || "Entity",
    required: options.required,
  });
  const dropdown = el("div", { class: "picker-dropdown", hidden: true });
  const wrap = el("div", { class: "picker-wrap" }, input, dropdown);

  let timer = null;
  const runSearch = async (q) => {
    try {
      const res = await api("POST", "/v1/search", {
        query: q,
        entry_types: options.targetTypes || [],
        is_entity: options.entitiesOnly !== false ? true : null,
        limit: 8,
      });
      for (const hit of res.hits || []) {
        cacheEntityTitle(hit.entry_id, hit.title);
      }
      const excluded = options.excludeIds || [];
      const hits = (res.hits || []).filter((hit) => !excluded.includes(hit.entry_id));
      if (!hits.length) {
        setChildren(dropdown, el("div", { class: "hint pad-menu" }, "No matching entities."));
      } else {
        setChildren(
          dropdown,
          hits.map((hit) =>
            el(
              "button",
              {
                type: "button",
                class: "picker-option",
                onmousedown: (event) => {
                  event.preventDefault();
                  input.value = hit.entry_id;
                  dropdown.hidden = true;
                  input.dispatchEvent(new Event("change", { bubbles: true }));
                  if (options.onSelect) {
                    options.onSelect(hit);
                  }
                },
              },
              el("span", null, hit.title || hit.entry_id),
              badge(hit.entry_type),
              el("span", { class: "picker-id" }, `…${hit.entry_id.slice(-6)}`),
              hit.snippet ? el("span", { class: "hint" }, hit.snippet.slice(0, 60)) : null,
            ),
          ),
        );
      }
      dropdown.hidden = false;
    } catch {
      dropdown.hidden = true;
    }
  };

  input.addEventListener("input", () => {
    clearTimeout(timer);
    const q = input.value.trim();
    if (q.startsWith("ent_") && q.length >= 28) {
      dropdown.hidden = true;
      return;
    }
    timer = setTimeout(() => runSearch(q), 180);
  });
  input.addEventListener("focus", () => {
    const q = input.value.trim();
    if (!q.startsWith("ent_")) {
      runSearch(q);
    }
  });
  input.addEventListener("blur", () => {
    setTimeout(() => {
      dropdown.hidden = true;
    }, 150);
  });

  return { element: wrap, input };
}

// ---------------------------------------------------------------------------
// Attachments Preview / Download

export function isAudioFile(file) {
  return AUDIO_FILE_NAME.test(file.name) || /^audio\//i.test(file.type || "");
}

export function formatFileSize(bytes) {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  }
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

export function attachmentSha(refOrSha) {
  const str = String(refOrSha || "").trim();
  return str.startsWith("attachment:") ? str.slice("attachment:".length) : str;
}

export async function openAttachment(refOrSha) {
  const sha = attachmentSha(refOrSha);
  const { contentType, url } = await apiFetchBlob(`/v1/attachments/${encodeURIComponent(sha)}`);
  if (contentType.startsWith("image/")) {
    openModal({
      title: `Attachment ${sha.slice(0, 12)}…`,
      wide: true,
      body: el("img", { src: url, alt: "Attachment preview", class: "preview-img" }),
      footer: el(
        "a",
        { href: url, download: `attachment-${sha.slice(0, 12)}`, class: "button primary" },
        svgIcon("download", 14),
        "Download",
      ),
      onClose: () => URL.revokeObjectURL(url),
    });
  } else {
    const link = el("a", { href: url, download: `attachment-${sha.slice(0, 12)}` });
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}

// ---------------------------------------------------------------------------
// Paging & List Editor

export function offsetFrom(route, name = "offset") {
  const offset = Number(route.query.get(name));
  return Number.isInteger(offset) && offset > 0 ? Math.min(offset, MAX_PAGE_OFFSET) : 0;
}

export function hrefWithOffset(name, offset) {
  const route = currentRoute();
  const query = new URLSearchParams(route.query);
  if (offset > 0) {
    query.set(name, String(offset));
  } else {
    query.delete(name);
  }
  const path = [route.name, ...route.segments].map(encodeURIComponent).join("/");
  const queryText = query.toString();
  return `#/${path}${queryText ? `?${queryText}` : ""}`;
}

export function pageControls(from, shown, hasPrevious, hasNext, goPrevious, goNext) {
  if (!hasPrevious && !hasNext) {
    return null;
  }
  return el(
    "nav",
    { class: "pager", "aria-label": "Pages" },
    el("button", { type: "button", class: "small", disabled: !hasPrevious, onclick: goPrevious }, "← Previous"),
    el("span", { class: "hint" }, shown ? `${from + 1}–${from + shown}` : "Empty page"),
    el("button", { type: "button", class: "small", disabled: !hasNext, onclick: goNext }, "Next →"),
  );
}

export function pager(page, shown, name = "offset") {
  if (!page) {
    return null;
  }
  return pageControls(
    page.offset,
    shown,
    page.offset > 0,
    page.next_offset !== null && page.next_offset !== undefined,
    () => navigate(hrefWithOffset(name, Math.max(0, page.offset - page.limit))),
    () => navigate(hrefWithOffset(name, page.next_offset)),
  );
}

export function listEditor(initialValues, placeholder, addText) {
  const rows = el("div", { class: "stack-sm" });
  const addRow = (value) => {
    const input = el("input", { type: "text", value: value || "", placeholder });
    const remove = el("button", { type: "button", class: "small icon-btn", "aria-label": "Remove" }, svgIcon("close", 13));
    const row = el("div", { class: "row-inline" }, el("div", { class: "grow" }, input), remove);
    remove.addEventListener("click", () => row.remove());
    rows.append(row);
    return input;
  };
  for (const value of initialValues || []) {
    addRow(value);
  }
  const add = el("button", { type: "button", class: "small" }, svgIcon("plus", 13), addText || "Add");
  add.addEventListener("click", () => addRow("").focus());
  return {
    element: el("div", { class: "stack-sm" }, rows, el("div", null, add)),
    values: () =>
      [...rows.querySelectorAll("input")]
        .map((input) => input.value.trim())
        .filter(Boolean),
  };
}

// ---------------------------------------------------------------------------
// Dates, Money, Slugs, CSV, Tar

export function pad(number) {
  return String(number).padStart(2, "0");
}

export function localToday() {
  const now = new Date();
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

export function daysAgoIso(days) {
  const d = new Date();
  d.setDate(d.getDate() - days);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

export function daysFromToday(isoDate) {
  const [year, month, day] = isoDate.split("-").map(Number);
  const [todayYear, todayMonth, todayDay] = localToday().split("-").map(Number);
  return Math.round((Date.UTC(year, month - 1, day) - Date.UTC(todayYear, todayMonth - 1, todayDay)) / 86400000);
}

export function relativeDay(isoDate) {
  const days = daysFromToday(isoDate);
  if (days === 0) return { text: "today", tone: "warning" };
  if (days === 1) return { text: "tomorrow", tone: "" };
  if (days === -1) return { text: "1 day overdue", tone: "danger" };
  if (days < 0) return { text: `${-days} days overdue`, tone: "danger" };
  return { text: `in ${days} days`, tone: "" };
}

export function formatTimestamp(isoTimestamp) {
  if (!isoTimestamp) return "";
  const date = new Date(isoTimestamp);
  if (Number.isNaN(date.getTime())) {
    return isoTimestamp;
  }
  return date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

export function browserTimeZone() {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

export function formatMoney(value, defaultCurrency = "") {
  if (value === null || value === undefined) return "";
  if (typeof value === "number") {
    const formatted = value.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    return defaultCurrency ? `${formatted} ${defaultCurrency}` : formatted;
  }
  if (typeof value === "object" && typeof value.amount === "number") {
    const formatted = value.amount.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    const cur = value.currency || defaultCurrency || "";
    return cur ? `${formatted} ${cur}` : formatted;
  }
  return String(value);
}

export function slugify(text, sep = "-") {
  const base = String(text || "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, sep)
    .replace(new RegExp(`^${sep}+|${sep}+$`, "g"), "")
    .slice(0, 62);
  if (!base) return "";
  return /^[a-z]/.test(base) ? base : `t${sep}${base}`.slice(0, 62);
}

export function isValidTableSlug(slug) {
  return /^[a-z][a-z0-9_-]{0,62}$/.test(slug);
}

export function isValidColumnName(name) {
  return /^[a-z][a-z0-9_]{0,62}$/.test(name) && !name.startsWith("_") && !SQLITE_RESERVED.has(name);
}

export function escapeCsvField(raw) {
  const str = raw === null || raw === undefined ? "" : String(raw);
  if (/[",\r\n]/.test(str)) {
    return `"${str.replaceAll('"', '""')}"`;
  }
  return str;
}

export function downloadBlob(filename, content, mimeType) {
  const blob = content instanceof Blob ? content : new Blob([content], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const link = el("a", { href: url, download: filename });
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Builds an uncompressed POSIX ustar archive from [{ relative_path, content }]. */
export function buildTarArchive(files) {
  const encoder = new TextEncoder();
  const blocks = [];
  const writeOctal = (buf, offset, length, value) => {
    const oct = value.toString(8).padStart(length - 1, "0");
    for (let i = 0; i < length - 1; i++) {
      buf[offset + i] = oct.charCodeAt(i);
    }
    buf[offset + length - 1] = 0;
  };
  for (const file of files) {
    const data = encoder.encode(file.content);
    const header = new Uint8Array(512);
    const nameBytes = encoder.encode(file.relative_path.slice(0, 99));
    header.set(nameBytes, 0);
    writeOctal(header, 100, 8, 0o644);
    writeOctal(header, 108, 8, 0);
    writeOctal(header, 116, 8, 0);
    writeOctal(header, 124, 12, data.length);
    writeOctal(header, 136, 12, Math.floor(Date.now() / 1000));
    header.fill(32, 148, 156);
    header[156] = 48; // '0' regular file
    header.set(encoder.encode("ustar\0"), 257);
    header.set(encoder.encode("00"), 263);
    let checksum = 0;
    for (let i = 0; i < 512; i++) checksum += header[i];
    const chk = checksum.toString(8).padStart(6, "0");
    for (let i = 0; i < 6; i++) header[148 + i] = chk.charCodeAt(i);
    header[154] = 0;
    header[155] = 32;
    blocks.push(header);
    const paddedLen = Math.ceil(data.length / 512) * 512;
    if (paddedLen > 0) {
      const contentBlock = new Uint8Array(paddedLen);
      contentBlock.set(data, 0);
      blocks.push(contentBlock);
    }
  }
  blocks.push(new Uint8Array(1024));
  return new Blob(blocks, { type: "application/x-tar" });
}

// ---------------------------------------------------------------------------
// Safe Markdown + Wikilinks + Citations Renderer

const INLINE_PATTERN =
  /(`[^`\n]+`)|(\[\[[^\]\n]+\]\])|(\[entry:(ent_[0-9A-Za-z]{26})\])|(\[row:(row_[0-9A-Za-z]{26})\])|(\*\*[^*\n]+\*\*)|(\*[^*\s][^*\n]*\*)|(_[^_\s][^_\n]*_)|(\[[^\]\n]+\]\([^)\s]+\))/g;

function linkDestination(target, links) {
  const written = target.trim();
  if (Array.isArray(links)) {
    const matched = links.find((item) => item.target === written);
    if (matched && matched.resolved_id) {
      return matched.resolved_id;
    }
  }
  return written;
}

function linkDisplayText(targetPart, label, links) {
  if (label) {
    return label.trim();
  }
  const written = targetPart.trim();
  if (Array.isArray(links)) {
    const matched = links.find((item) => item.target === written);
    if (matched && matched.target_title) {
      return matched.target_title;
    }
  }
  return written;
}

function renderInline(text, links, citationMap) {
  const nodes = [];
  let position = 0;
  for (const match of text.matchAll(INLINE_PATTERN)) {
    if (match.index > position) {
      nodes.push(text.slice(position, match.index));
    }
    const [token] = match;
    if (match[1]) {
      nodes.push(el("code", null, token.slice(1, -1)));
    } else if (match[2]) {
      const inner = token.slice(2, -2);
      const [targetPart, label] = inner.split("|", 2);
      const target = targetPart.split("#", 1)[0];
      const display = linkDisplayText(targetPart, label, links);
      if (target.trim()) {
        nodes.push(el("a", { href: entryHref(linkDestination(target, links)) }, display));
      } else {
        nodes.push(token);
      }
    } else if (match[4]) {
      const entryId = match[4];
      const cite = citationMap.get(`entry:${entryId}`);
      const label = cite ? cite.title || entryId : entryId.slice(0, 12) + "…";
      nodes.push(el("a", { class: "citation-chip", href: entryHref(entryId), title: entryId }, label));
    } else if (match[6]) {
      const rowId = match[6];
      const cite = citationMap.get(`row:${rowId}`);
      if (cite && cite.table) {
        const label = cite.label ? `${cite.table}: ${cite.label}` : `${cite.table}:${rowId.slice(0, 10)}…`;
        nodes.push(
          el(
            "a",
            {
              class: "citation-chip row-cite",
              href: `#/tables/${encodeURIComponent(cite.table)}?highlight=${encodeURIComponent(rowId)}`,
              title: rowId,
            },
            label,
          ),
        );
      } else {
        nodes.push(el("code", null, rowId));
      }
    } else if (match[7]) {
      nodes.push(el("strong", null, renderInline(token.slice(2, -2), links, citationMap)));
    } else if (match[8] || match[9]) {
      nodes.push(el("em", null, renderInline(token.slice(1, -1), links, citationMap)));
    } else if (match[10]) {
      const split = token.lastIndexOf("](");
      const label = token.slice(1, split);
      const url = token.slice(split + 2, -1);
      nodes.push(
        /^(https?:|mailto:)/i.test(url)
          ? el("a", { href: url, rel: "noopener noreferrer", target: "_blank" }, label)
          : token,
      );
    }
    position = match.index + token.length;
  }
  if (position < text.length) {
    nodes.push(text.slice(position));
  }
  return nodes;
}

export function renderMarkdown(markdown, links = [], citations = []) {
  const citationMap = new Map();
  for (const c of citations || []) {
    if (c.kind === "entry") {
      citationMap.set(`entry:${c.id}`, c);
    } else if (c.kind === "row") {
      citationMap.set(`row:${c.id}`, c);
    }
  }
  const container = el("div", { class: "body" });
  const lines = String(markdown || "").replace(/\r\n?/g, "\n").split("\n");
  let paragraph = [];
  let list = null;
  let quote = [];

  const flushParagraph = () => {
    if (paragraph.length) {
      container.append(el("p", null, renderInline(paragraph.join(" "), links, citationMap)));
      paragraph = [];
    }
  };
  const flushList = () => {
    if (list) {
      container.append(list);
      list = null;
    }
  };
  const flushQuote = () => {
    if (quote.length) {
      container.append(el("blockquote", null, renderInline(quote.join(" "), links, citationMap)));
      quote = [];
    }
  };
  const flushAll = () => {
    flushParagraph();
    flushList();
    flushQuote();
  };

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    const fence = line.match(/^\s*(```|~~~)/);
    if (fence) {
      flushAll();
      const code = [];
      index += 1;
      while (index < lines.length && !lines[index].trimStart().startsWith(fence[1])) {
        code.push(lines[index]);
        index += 1;
      }
      container.append(el("pre", null, el("code", null, code.join("\n"))));
      continue;
    }
    if (!line.trim()) {
      flushAll();
      continue;
    }
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      flushAll();
      const level = Math.min(heading[1].length + 2, 6);
      container.append(el(`h${level}`, null, renderInline(heading[2], links, citationMap)));
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      flushAll();
      container.append(el("hr"));
      continue;
    }
    const quoteLine = line.match(/^\s*>\s?(.*)$/);
    if (quoteLine) {
      flushParagraph();
      flushList();
      quote.push(quoteLine[1]);
      continue;
    }
    const bullet = line.match(/^\s*[-*+]\s+(?:\[([ xX])\]\s+)?(.*)$/);
    const numbered = line.match(/^\s*\d+[.)]\s+(.*)$/);
    if (bullet || numbered) {
      flushParagraph();
      flushQuote();
      const tag = bullet ? "ul" : "ol";
      if (!list || list.tagName.toLowerCase() !== tag) {
        flushList();
        list = el(tag);
      }
      const content = bullet ? bullet[2] : numbered[1];
      const task = bullet && bullet[1] !== undefined;
      list.append(
        el(
          "li",
          null,
          task ? `${bullet[1].trim() ? "☑" : "☐"} ` : null,
          renderInline(content, links, citationMap),
        ),
      );
      continue;
    }
    if (list && /^\s{2,}\S/.test(line)) {
      list.lastElementChild.append(" ", ...renderInline(line.trim(), links, citationMap));
      continue;
    }
    flushList();
    flushQuote();
    paragraph.push(line.trim());
  }
  flushAll();
  return container;
}
