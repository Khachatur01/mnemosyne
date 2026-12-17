// Mnemosyne web UI: a single-page app over the mnemosyne-server REST API, reached
// through mnemosyne-web's `api/` pass-through. Entry bodies, titles and model
// output are untrusted, so all content is added as text nodes or through
// `element()`; nothing is assigned to `innerHTML`.
"use strict";

const TOKEN_KEY = "mnemosyne.token";
// The most lead days a reminder setting may have (the server's limit).
const MAX_LEAD_DAYS = 8;
// The most turns a conversation with the assistant sends (the server's limit).
const MAX_CONVERSATION_TURNS = 60;
const ATTRIBUTIONS = {
  "stated-by-owner": "stated by owner",
  "stated-by-other": "stated by someone else",
  "ai-inferred": "inferred by AI",
};

const state = {
  token: null,
  session: null,
  flash: null,
  renderGeneration: 0,
  conversation: newConversation(),
};

/**
 * The conversation with the assistant, kept for this page session only: the
 * server remembers nothing between calls. `generation` changes when a new
 * conversation starts, so a late answer to the old one is dropped; `view` is
 * the open Assistant view's `{ paint, input }`, if any.
 */
function newConversation() {
  return { turns: [], pending: false, error: null, draft: "", generation: 0, view: null };
}

// ---------------------------------------------------------------------------
// Storage

function readStoredToken() {
  try {
    return sessionStorage.getItem(TOKEN_KEY) || localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

function storeToken(token, keepSignedIn) {
  try {
    sessionStorage.setItem(TOKEN_KEY, token);
    if (keepSignedIn) {
      localStorage.setItem(TOKEN_KEY, token);
    } else {
      localStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // Storage may be unavailable (private mode); the session lasts until reload.
  }
}

function forgetToken() {
  try {
    sessionStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing stored.
  }
}

// ---------------------------------------------------------------------------
// DOM

const PROPERTY_ATTRIBUTES = new Set([
  "value",
  "checked",
  "disabled",
  "selected",
  "required",
  "multiple",
  "hidden",
  "autofocus",
]);

/** Builds an element; string children become text nodes. */
function element(tag, attributes, ...children) {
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
    } else {
      node.setAttribute(name, value === true ? "" : String(value));
    }
  }
  appendChildren(node, children);
  return node;
}

function appendChildren(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) {
      continue;
    }
    parent.append(child instanceof Node ? child : String(child));
  }
}

function badge(text, tone) {
  return element("span", { class: tone ? `badge ${tone}` : "badge" }, text);
}

function notice(tone, ...children) {
  return element("div", { class: `notice ${tone}`, role: tone === "error" ? "alert" : "status" }, ...children);
}

function spinnerNotice(text) {
  return notice("info", element("span", { class: "spinner", "aria-hidden": "true" }), text);
}

function emptyState(text) {
  return element("p", { class: "empty" }, text);
}

function labelled(labelText, control, hint) {
  return element("label", null, labelText, hint ? element("span", { class: "hint" }, hint) : null, control);
}

function checkbox(labelText, checked, attributes) {
  const input = element("input", { type: "checkbox", checked, ...attributes });
  return { input, label: element("label", { class: "check" }, input, labelText) };
}

function select(options, selectedValue, attributes) {
  return element(
    "select",
    attributes,
    options.map(([value, text]) => element("option", { value, selected: value === selectedValue }, text)),
  );
}

/** Runs `action` with `button` disabled, showing errors in `messageArea`. */
async function busy(button, messageArea, action) {
  button.disabled = true;
  if (messageArea) {
    messageArea.replaceChildren();
  }
  try {
    await action();
  } catch (error) {
    if (messageArea) {
      messageArea.replaceChildren(errorNotice(error));
    } else {
      setFlash("error", describeError(error));
      render();
    }
  } finally {
    button.disabled = false;
  }
}

// ---------------------------------------------------------------------------
// Routing

function entryPathSegments(path) {
  return path.split("/").map(encodeURIComponent).join("/");
}

function entryHref(path) {
  return `#/entry/${entryPathSegments(path)}`;
}

function routeHref(name, parameters) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(parameters || {})) {
    if (value !== undefined && value !== null && value !== "" && value !== false) {
      query.set(key, value === true ? "1" : String(value));
    }
  }
  const queryText = query.toString();
  return `#/${name}${queryText ? `?${queryText}` : ""}`;
}

function currentRoute() {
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

function navigate(href) {
  if (location.hash === href) {
    render();
  } else {
    location.hash = href;
  }
}

/** A card with a heading, an optional lede, and content. */
function sectionCard(title, lede, ...children) {
  return element(
    "section",
    { class: "card stack" },
    element("h3", null, title),
    lede ? element("p", { class: "hint" }, lede) : null,
    ...children,
  );
}

/** A collapsible section, open or closed to start. */
function details(summary, open, ...children) {
  return element("details", { class: "editor", open }, element("summary", null, summary), element("div", { class: "stack" }, ...children));
}

// ---------------------------------------------------------------------------
// Paging

/** How many items one page of a list shows. */
const PAGE_SIZE = 25;
/** The deepest page start the server accepts. */
const MAX_PAGE_OFFSET = 10000;

/** Where a list starts, from `name` in the address (`offset` by default). */
function offsetFrom(route, name) {
  const offset = Number(route.query.get(name || "offset"));
  return Number.isInteger(offset) && offset > 0 ? Math.min(offset, MAX_PAGE_OFFSET) : 0;
}

/** The current address with the list starting at `offset`. */
function hrefWithOffset(name, offset) {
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

/** Previous and Next with the range shown, or nothing when one page holds everything. */
function pageControls(from, shown, hasPrevious, hasNext, goPrevious, goNext) {
  if (!hasPrevious && !hasNext) {
    return null;
  }
  return element(
    "nav",
    { class: "pager", "aria-label": "Pages" },
    element("button", { type: "button", class: "small", disabled: !hasPrevious, onclick: goPrevious }, "← Previous"),
    element("span", { class: "hint" }, shown ? `${from + 1}–${from + shown}` : "Nothing on this page"),
    element("button", { type: "button", class: "small", disabled: !hasNext, onclick: goNext }, "Next →"),
  );
}

/** Page controls for a list the server pages; `name` is its offset in the address. */
function pager(page, shown, name) {
  const offsetName = name || "offset";
  if (!page) {
    return null;
  }
  return pageControls(
    page.offset,
    shown,
    page.offset > 0,
    page.next_offset !== null && page.next_offset !== undefined,
    () => navigate(hrefWithOffset(offsetName, Math.max(0, page.offset - page.limit))),
    () => navigate(hrefWithOffset(offsetName, page.next_offset)),
  );
}

/** A list the browser already holds, shown a page at a time. `options` may
 *  set the list element's `tag` and `attributes`, and the page `size`. */
function pagedList(items, renderItem, options) {
  const settings = options || {};
  const pageSize = settings.size || PAGE_SIZE;
  const list = element(settings.tag || "div", settings.attributes || null);
  const wrapper = element("div", null, list);
  const show = (offset) => {
    const shown = items.slice(offset, offset + pageSize);
    list.replaceChildren(...shown.map(renderItem).flat(Infinity).filter(Boolean));
    const controls = pageControls(
      offset,
      shown.length,
      offset > 0,
      offset + pageSize < items.length,
      () => show(Math.max(0, offset - pageSize)),
      () => show(offset + pageSize),
    );
    wrapper.replaceChildren(...[list, controls].filter(Boolean));
  };
  show(0);
  return wrapper;
}


/** Links to an entry; wikilink targets may omit `.md`. */
function linkTargetPath(target) {
  const trimmed = target.trim().replace(/^\.\//, "").replace(/^\/+/, "");
  return trimmed.endsWith(".md") ? trimmed : `${trimmed}.md`;
}

/** The entry path a link written in an entry leads to. `links`, when the
 *  server sent it with the entry, decides: it resolves `[[name]]` links the
 *  browser cannot. */
function linkDestination(target, links) {
  const written = target.trim();
  if (links && Object.prototype.hasOwnProperty.call(links, written) && links[written]) {
    return links[written];
  }
  return linkTargetPath(written);
}

// ---------------------------------------------------------------------------
// API

class ApiError extends Error {
  constructor(status, code, message) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

function apiHeaders() {
  const headers = { Accept: "application/json" };
  if (state.token) {
    headers.Authorization = `Bearer ${state.token}`;
  }
  return headers;
}

async function api(method, path, body) {
  const headers = apiHeaders();
  const init = { method, headers, cache: "no-store", credentials: "omit" };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  return apiSend(path, init);
}

/** POSTs a file's bytes as they are, with its media type (or
 *  `application/octet-stream` when the browser knows none). */
async function apiUpload(path, file) {
  const headers = apiHeaders();
  headers["Content-Type"] = file.type || "application/octet-stream";
  return apiSend(path, { method: "POST", headers, body: file, cache: "no-store", credentials: "omit" });
}

async function apiSend(path, init) {
  let response;
  try {
    response = await fetch(`api${path}`, init);
  } catch {
    throw new ApiError(0, "network", "Cannot reach the memory web server.");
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

function describeError(error) {
  if (error instanceof ApiError) {
    if (error.status === 503 && error.code === "not_configured") {
      return `Not available on this server: ${error.message}`;
    }
    return error.message;
  }
  return String(error && error.message ? error.message : error);
}

function errorNotice(error) {
  return notice("error", describeError(error));
}

// ---------------------------------------------------------------------------
// Session

/** Whether this server delivers reminders; the owner token may do everything else. */
function remindersAvailable() {
  return Boolean(state.session && state.session.reminders_available);
}

function signOut(message) {
  forgetToken();
  state.token = null;
  state.session = null;
  state.conversation = newConversation();
  if (message) {
    setFlash("warning", message);
  }
  navigate("#/");
}

function setFlash(tone, message) {
  state.flash = { tone, message };
}

function takeFlash() {
  const flash = state.flash;
  state.flash = null;
  return flash ? notice(flash.tone, flash.message) : null;
}

// ---------------------------------------------------------------------------
// Dates

function pad(number) {
  return String(number).padStart(2, "0");
}

function localToday() {
  const now = new Date();
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

function daysFromToday(isoDate) {
  const [year, month, day] = isoDate.split("-").map(Number);
  const [todayYear, todayMonth, todayDay] = localToday().split("-").map(Number);
  const millisecondsPerDay = 86400000;
  return Math.round((Date.UTC(year, month - 1, day) - Date.UTC(todayYear, todayMonth - 1, todayDay)) / millisecondsPerDay);
}

function relativeDay(isoDate) {
  const days = daysFromToday(isoDate);
  if (days === 0) {
    return { text: "today", tone: "today" };
  }
  if (days === 1) {
    return { text: "tomorrow", tone: "" };
  }
  if (days === -1) {
    return { text: "1 day overdue", tone: "overdue" };
  }
  if (days < 0) {
    return { text: `${-days} days overdue`, tone: "overdue" };
  }
  return { text: `in ${days} days`, tone: "" };
}

function formatTimestamp(isoTimestamp) {
  const date = new Date(isoTimestamp);
  if (Number.isNaN(date.getTime())) {
    return isoTimestamp;
  }
  return date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

function browserTimeZone() {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
  } catch {
    return "UTC";
  }
}

// ---------------------------------------------------------------------------
// Markdown (a safe subset, built as DOM nodes)

const INLINE_PATTERN =
  /(`[^`\n]+`)|(\[\[[^\]\n]+\]\])|(\*\*[^*\n]+\*\*)|(\*[^*\s][^*\n]*\*)|(_[^_\s][^_\n]*_)|(\[[^\]\n]+\]\([^)\s]+\))/g;

function renderInline(text, links) {
  const nodes = [];
  let position = 0;
  for (const match of text.matchAll(INLINE_PATTERN)) {
    if (match.index > position) {
      nodes.push(text.slice(position, match.index));
    }
    const [token] = match;
    if (match[1]) {
      nodes.push(element("code", null, token.slice(1, -1)));
    } else if (match[2]) {
      const inner = token.slice(2, -2);
      const [targetPart, label] = inner.split("|", 2);
      const target = targetPart.split("#", 1)[0];
      const text = (label || targetPart).trim();
      if (target.trim()) {
        nodes.push(element("a", { href: entryHref(linkDestination(target, links)) }, text));
      } else {
        nodes.push(token);
      }
    } else if (match[3]) {
      nodes.push(element("strong", null, renderInline(token.slice(2, -2), links)));
    } else if (match[4] || match[5]) {
      nodes.push(element("em", null, renderInline(token.slice(1, -1), links)));
    } else if (match[6]) {
      const split = token.lastIndexOf("](");
      const label = token.slice(1, split);
      const url = token.slice(split + 2, -1);
      nodes.push(
        /^(https?:|mailto:)/i.test(url)
          ? element("a", { href: url, rel: "noopener noreferrer", target: "_blank" }, label)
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

function renderMarkdown(markdown, links) {
  const container = element("div", { class: "body" });
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n");
  let paragraph = [];
  let list = null;
  let quote = [];

  const flushParagraph = () => {
    if (paragraph.length) {
      container.append(element("p", null, renderInline(paragraph.join(" "), links)));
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
      container.append(element("blockquote", null, renderInline(quote.join(" "), links)));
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
      container.append(element("pre", null, element("code", null, code.join("\n"))));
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
      container.append(element(`h${level}`, null, renderInline(heading[2], links)));
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      flushAll();
      container.append(element("hr"));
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
        list = element(tag);
      }
      const content = bullet ? bullet[2] : numbered[1];
      const task = bullet && bullet[1] !== undefined;
      list.append(
        element(
          "li",
          null,
          task ? `${bullet[1].trim() ? "☑" : "☐"} ` : null,
          renderInline(content, links),
        ),
      );
      continue;
    }
    if (list && /^\s{2,}\S/.test(line)) {
      list.lastElementChild.append(" ", ...renderInline(line.trim(), links));
      continue;
    }
    flushList();
    flushQuote();
    paragraph.push(line.trim());
  }
  flushAll();
  return container;
}

// ---------------------------------------------------------------------------
// Shared pieces

function attributionBadge(attribution) {
  if (!attribution) {
    return null;
  }
  return badge(ATTRIBUTIONS[attribution] || attribution, attribution === "ai-inferred" ? "warning" : "");
}

function statusBadge(status) {
  const tone = { active: "success", inbox: "accent", contested: "danger", archived: "" }[status];
  return badge(status, tone);
}

function staleBadge(staleAfter) {
  if (staleAfter && daysFromToday(staleAfter) < 0) {
    return badge(`stale since ${staleAfter}`, "warning");
  }
  return null;
}

function entryLink(path, text) {
  return element("a", { href: entryHref(path) }, text || path);
}

function viewHeader(title, lede, ...extra) {
  return element(
    "div",
    null,
    element("div", { class: "view-header" }, element("h2", null, title), ...extra),
    lede ? element("p", { class: "lede" }, lede) : null,
  );
}

/** The entry types this server offers, in the admin's order, from the session. */
function entryTypes() {
  return (state.session && state.session.entry_types) || [];
}

/** Whether entries of type `name` have due dates and reminders. */
function hasDueDates(name) {
  return entryTypes().some((definition) => definition.name === name && definition.due_dates);
}

/** Whether entries of type `name` may carry a repeating reminder. */
function hasSchedules(name) {
  return entryTypes().some((definition) => definition.name === name && definition.schedules);
}

/** A picker of offered entry types; `anyText` adds an "any" choice. */
function entryTypeSelect(selected, anyText, attributes) {
  const options = entryTypes().map((definition) => [definition.name, definition.name]);
  return select(anyText ? [["", anyText], ...options] : options, selected, attributes);
}

/**
 * An editable list of one-line values: one input per value, with Add and
 * Remove buttons, instead of comma-separated text that can be mistyped.
 */
function listEditor(initialValues, placeholder, addText) {
  const rows = element("div", { class: "list-editor" });
  const addRow = (value) => {
    const input = element("input", { type: "text", value: value || "", placeholder });
    const remove = element("button", { type: "button", class: "small", "aria-label": "Remove" }, "×");
    const row = element("div", { class: "row-inline" }, input, remove);
    remove.addEventListener("click", () => row.remove());
    rows.append(row);
    return input;
  };
  for (const value of initialValues) {
    addRow(value);
  }
  const add = element("button", { type: "button", class: "small" }, addText || "Add");
  add.addEventListener("click", () => addRow("").focus());
  return {
    element: element("div", { class: "stack" }, rows, element("div", null, add)),
    values: () =>
      [...rows.querySelectorAll("input")]
        .map((input) => input.value.trim())
        .filter(Boolean),
  };
}

let pickerCounter = 0;

/**
 * An entry picker: type part of a title, then choose from the
 * matching entries. Its value is an entry path.
 */
function entryPicker(initialPath, attributes) {
  pickerCounter += 1;
  const listId = `entry-picker-${pickerCounter}`;
  const options = element("datalist", { id: listId });
  const input = element("input", {
    type: "text",
    class: "path",
    value: initialPath || "",
    list: listId,
    pattern: "[^\\s]+\\.md",
    placeholder: "Type part of a title, then choose",
    autocomplete: "off",
    ...attributes,
  });
  let pending = null;
  input.addEventListener("input", () => {
    clearTimeout(pending);
    const query = input.value.trim();
    if (query.length < 2 || query.endsWith(".md")) {
      return;
    }
    pending = setTimeout(async () => {
      try {
        const response = await api("POST", "/v1/search", { query, limit: 10 });
        options.replaceChildren(
          ...response.hits.map((hit) => element("option", { value: hit.path }, hit.title || hit.path)),
        );
      } catch {
        // Suggestions are a convenience; the server checks the path anyway.
      }
    }, 250);
  });
  return { element: element("div", null, input, options), input };
}

// ---------------------------------------------------------------------------
// Sign in

function signInView() {
  const tokenInput = element("input", {
    type: "password",
    name: "token",
    autocomplete: "off",
    spellcheck: "false",
    required: true,
    autofocus: true,
    placeholder: "Paste the owner token",
  });
  const keep = checkbox("Keep me signed in on this device", false);
  const messageArea = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Sign in");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, messageArea, async () => {
          state.token = tokenInput.value.trim();
          try {
            state.session = await api("GET", "/v1/session");
          } catch (error) {
            state.token = null;
            if (error instanceof ApiError && error.status === 401) {
              throw new Error("That token was not accepted.");
            }
            throw error;
          }
          storeToken(state.token, keep.input.checked);
          navigate(location.hash && location.hash !== "#/" ? location.hash : defaultRoute());
        });
      },
    },
    labelled("Owner token", tokenInput, "The token in admin.token in the server's state directory. It is sent only to this server."),
    keep.label,
    element("div", { class: "actions" }, submit),
    messageArea,
  );
  return element(
    "main",
    null,
    element(
      "div",
      { class: "signin" },
      element("h1", null, element("img", { src: "icon.svg", alt: "" }), "Mnemosyne"),
      takeFlash(),
      form,
    ),
  );
}

// ---------------------------------------------------------------------------
// Layout

function navigationItems() {
  // The owner token may do everything; only what the server offers varies.
  const items = [["search", "Search"]];
  if (VIEWS.graph) {
    items.push(["graph", "Graph"]);
  }
  items.push(["assistant", "Assistant"], ["inbox", "Inbox"], ["commitments", "Commitments"], ["remember", "Remember"], ["ingest", "Ingest"]);
  if (remindersAvailable()) {
    items.push(["reminders", "Reminders"]);
  }
  items.push(["account", "Settings"]);
  if (VIEWS.admin) {
    items.push(["admin", "Admin"]);
  }
  return items;
}

function defaultRoute() {
  const [first] = navigationItems();
  return `#/${first[0]}`;
}

function layout(routeName, content) {
  const nav = element(
    "nav",
    { class: "nav", "aria-label": "Sections" },
    navigationItems().map(([name, text]) =>
      element(
        "a",
        { href: `#/${name}`, "aria-current": name === routeName || (routeName === "entry" && name === "search") ? "page" : null },
        text,
      ),
    ),
  );
  const header = element(
    "header",
    { class: "topbar" },
    element("a", { class: "brand", href: defaultRoute() }, element("img", { src: "icon.svg", alt: "" }), "Mnemosyne"),
    nav,
    element(
      "div",
      { class: "who" },
      element("button", { type: "button", class: "small", onclick: () => signOut() }, "Sign out"),
    ),
  );
  return [header, element("main", null, takeFlash(), content)];
}

// ---------------------------------------------------------------------------
// Search

async function searchView(route) {
  const query = route.query.get("q") || "";
  const entryType = route.query.get("type") || "";
  const queryInput = element("input", {
    type: "search",
    value: query,
    placeholder: "What do you want to recall?",
    "aria-label": "Search query",
    autofocus: !query,
  });
  const typeSelect = select(
    [["", "Any type"], ...entryTypes().map((definition) => [definition.name, definition.name])],
    entryType,
    { "aria-label": "Entry type" },
  );
  const inbox = checkbox("Inbox", route.query.has("inbox"));
  const archived = checkbox("Archived", route.query.has("archived"));
  const asOfInput = element("input", {
    type: "date",
    value: route.query.get("asof") || "",
    "aria-label": "Rank as of date",
    title: "Rank staleness as of this date (default: today)",
  });
  const form = element(
    "form",
    {
      class: "filters",
      role: "search",
      onsubmit: (event) => {
        event.preventDefault();
        navigate(
          routeHref("search", {
            q: queryInput.value.trim(),
            type: typeSelect.value,
            inbox: inbox.input.checked,
            archived: archived.input.checked,
            asof: asOfInput.value,
          }),
        );
      },
    },
    element("div", { class: "grow" }, queryInput),
    typeSelect,
    inbox.label,
    archived.label,
    element("label", { class: "check" }, "As of", asOfInput),
    element("button", { type: "submit", class: "primary" }, "Search"),
  );
  const results = element("div");
  const view = element("div", null, viewHeader("Search", "Reviewed knowledge in your vault."), form, results);
  if (!query) {
    results.append(emptyState("Search titles and text of your entries. Inbox and archived entries are left out unless you tick them."));
    return view;
  }
  results.append(spinnerNotice("Searching…"));
  try {
    const response = await api("POST", "/v1/search", {
      query,
      entry_types: entryType ? [entryType] : [],
      include_inbox: route.query.has("inbox"),
      include_archived: route.query.has("archived"),
      as_of_date: route.query.get("asof") || null,
      limit: PAGE_SIZE,
      offset: offsetFrom(route),
    });
    results.replaceChildren();
    if (!response.hits.length && !response.page.offset) {
      results.append(emptyState(`Nothing found for “${query}”.`));
    }
    for (const hit of response.hits) {
      results.append(
        element(
          "article",
          { class: "card" },
          element("h3", null, entryLink(hit.path, hit.title || hit.path)),
          element(
            "div",
            { class: "meta" },
            badge(hit.entry_type, "accent"),
            hit.status !== "active" ? statusBadge(hit.status) : null,
            staleBadge(hit.stale_after),
            element("span", { class: "path" }, hit.path),
          ),
          hit.snippet ? element("p", { class: "snippet" }, hit.snippet) : null,
        ),
      );
    }
    results.append(...[pager(response.page, response.hits.length)].filter(Boolean));
  } catch (error) {
    results.replaceChildren(errorNotice(error));
  }
  return view;
}

// ---------------------------------------------------------------------------
// Entry

function completionButton(path, completed, messageArea) {
  const button = element(
    "button",
    {
      type: "button",
      class: completed ? "" : "primary",
      onclick: () =>
        busy(button, messageArea, async () => {
          const response = await api("POST", "/v1/commitments/complete", {
            path,
            completed_on: completed ? null : localToday(),
            reopen: Boolean(completed),
          });
          setFlash(
            "success",
            response.completed ? `Marked done on ${response.completed}.` : "Reopened; reminders resume.",
          );
          render();
        }),
    },
    completed ? "Reopen" : "Mark done",
  );
  return button;
}

function formatExtraValue(value) {
  if (value === null || value === undefined) {
    return "";
  }
  if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  if (Array.isArray(value) && value.every((item) => typeof item !== "object")) {
    return value.join(", ");
  }
  return JSON.stringify(value);
}

async function entryView(route) {
  const path = route.segments.join("/");
  if (!path) {
    return notice("error", "This link does not name an entry.");
  }
  const entry = await api("GET", `/v1/entries/${entryPathSegments(path)}`);
  const messageArea = element("div");
  const fields = element("dl", { class: "fields" });
  const addField = (name, value) => {
    if (value !== null && value !== undefined && value !== "" && !(Array.isArray(value) && !value.length)) {
      fields.append(element("dt", null, name), element("dd", null, value));
    }
  };
  addField("Path", element("span", { class: "path" }, entry.path));
  addField("Author", entry.author);
  addField("Stale after", entry.stale_after);
  addField(
    "Sources",
    entry.sources.length ? element("ul", null, entry.sources.map((source) => element("li", { class: "path" }, source))) : null,
  );
  for (const [key, value] of Object.entries(entry.extra)) {
    if (key === "attribution") {
      continue;
    }
    addField(key.replaceAll("_", " "), formatExtraValue(value));
  }

  const isCommitment = hasDueDates(entry.entry_type);
  const completed = isCommitment ? entry.extra.completed : null;
  // Outgoing links are listed as written; `links` says where each leads.
  const linkList = (title, written) =>
    element(
      "div",
      null,
      element("h4", null, title),
      written.length
        ? element(
            "ul",
            null,
            written.map((target) => element("li", null, entryLink(linkDestination(target, entry.links), target))),
          )
        : element("p", { class: "hint" }, "None"),
    );

  return element(
    "article",
    null,
    element(
      "p",
      null,
      element("button", { type: "button", class: "link", onclick: () => history.back() }, "← Back"),
    ),
    element("h2", null, entry.title || entry.path),
    element(
      "div",
      { class: "meta" },
      badge(entry.entry_type, "accent"),
      statusBadge(entry.status),
      attributionBadge(entry.attribution),
      staleBadge(entry.stale_after),
      completed ? badge(`done ${completed}`, "success") : null,
    ),
    messageArea,
    isCommitment && !["inbox", "archived"].includes(entry.status)
      ? element("div", { class: "actions" }, completionButton(entry.path, completed, messageArea))
      : null,
    element("div", { class: "card" }, renderMarkdown(entry.body, entry.links)),
    fields,
    element("div", { class: "links" }, linkList("Links to", entry.outgoing_links), linkList("Linked from", entry.backlinks)),
    VIEWS.graph && entry.status !== "inbox"
      ? element("p", null, element("a", { href: routeHref("graph", { focus: entry.path }) }, "Show in the graph"))
      : null,
    entryManagement(entry),
  );
}

// ---------------------------------------------------------------------------
// Changing an entry: edit, move, delete

/** The statuses an entry may be given next (the server's lifecycle rules). */
const STATUS_TRANSITIONS = {
  active: ["contested", "stale", "archived"],
  contested: ["active", "archived"],
  stale: ["active", "archived"],
  archived: ["active"],
};

/** A path as the server would take it: inside the vault, ending in `.md`. */
const ENTRY_PATH_PATTERN = /^[^\s]+\.md$/;

function plural(count, one, many) {
  return `${count} ${count === 1 ? one : many}`;
}

/** What happened besides the edit itself, for the notice after saving. */
function updateSummary(verb, response) {
  const parts = [verb];
  if (response.path !== response.previous_path) {
    parts.push(`now at ${response.path}`);
  }
  if (response.relinked.length) {
    parts.push(`${plural(response.relinked.length, "entry", "entries")} relinked`);
  }
  if (response.reminders_moved) {
    parts.push(`${plural(response.reminders_moved, "reminder", "reminders")} moved with it`);
  }
  return `${parts.join("; ")}.`;
}

/** A button that is disabled with its reason beside it while `reason()` gives one. */
function guardedButton(button, reason) {
  const why = element("span", { class: "hint" });
  const sync = () => {
    const text = reason();
    button.disabled = Boolean(text);
    button.title = text || "";
    why.textContent = text || "";
  };
  return { element: element("span", { class: "row-inline" }, button, why), sync };
}

/** Whether every visible control of `container` is valid; reports the first that is not. */
function visibleControlsValid(container) {
  const invalid = [...container.querySelectorAll("input, textarea, select")].find(
    (control) => !control.closest("[hidden]") && !control.checkValidity(),
  );
  if (invalid) {
    invalid.reportValidity();
    return false;
  }
  return true;
}

/** Text kept in `extra` under `key`, or "" when there is none. */
function extraText(entry, key) {
  const value = entry.extra[key];
  return typeof value === "string" ? value : "";
}

/**
 * Edits an entry's fields. Only changed fields are sent; clearing an
 * optional one sends `null`.
 */
function entryEditor(entry) {
  const titleInput = element("input", { type: "text", value: entry.title || "", maxlength: 300 });
  const bodyInput = element("textarea", { class: "tall", required: true });
  bodyInput.value = entry.body;

  const offered = entryTypes().some((definition) => definition.name === entry.entry_type);
  // A type the server no longer offers stays selectable only as it is.
  const typeSelect = offered
    ? entryTypeSelect(entry.entry_type)
    : select(
        [[entry.entry_type, `${entry.entry_type} (no longer offered)`], ...entryTypes().map((definition) => [definition.name, definition.name])],
        entry.entry_type,
      );
  const statusChoices = [entry.status, ...(STATUS_TRANSITIONS[entry.status] || [])];
  const statusSelect = select(
    statusChoices.map((status) => [status, status === entry.status ? `${status} (now)` : status]),
    entry.status,
  );
  const statusHint = element("span", { class: "hint" });
  const staleInput = element("input", { type: "date", value: entry.stale_after || "" });

  const currentDue = extraText(entry, "due");
  const currentRemind = extraText(entry, "remind");
  const currentUntil = extraText(entry, "remind_until");
  const dueInput = element("input", { type: "date", value: currentDue });
  const dueFields = element("div", { class: "row" }, labelled("Due", dueInput, "Empty for no due date."));
  const repeats = checkbox("Remind on a schedule", Boolean(currentRemind));
  const repeatBuilder = scheduleBuilder(currentRemind || undefined);
  const repeatUntil = element("input", { type: "date", value: currentUntil, "aria-label": "Until" });
  const repeatDetails = element(
    "div",
    { class: "stack" },
    repeatBuilder.element,
    labelled("Until", repeatUntil, "Optional; no reminders after this date."),
  );
  const scheduleFields = element("div", { class: "stack" }, repeats.label, repeatDetails);
  const typeWarning = element("div");

  const attributionSelect = select([["", "None"], ...Object.entries(ATTRIBUTIONS)], entry.attribution || "");
  const authorInput = element("input", { type: "text", value: entry.author || "", maxlength: 300 });
  const sources = listEditor(entry.sources, "https://…, meeting 2026-12-01", "Add source");

  const changes = () => {
    const update = {};
    const title = titleInput.value.trim();
    if (title !== (entry.title || "")) {
      update.title = title || null;
    }
    if (bodyInput.value.trimEnd() !== entry.body.trimEnd()) {
      update.body = bodyInput.value;
    }
    const entryType = typeSelect.value;
    if (entryType !== entry.entry_type) {
      update.entry_type = entryType;
    }
    if (statusSelect.value !== entry.status) {
      update.status = statusSelect.value;
    }
    if (staleInput.value !== (entry.stale_after || "")) {
      update.stale_after = staleInput.value || null;
    }
    // Fields the chosen type does not have are removed.
    const due = hasDueDates(entryType) ? dueInput.value : "";
    if (due !== currentDue) {
      update.due = due || null;
    }
    const remind = hasSchedules(entryType) && repeats.input.checked ? repeatBuilder.value() : "";
    if (remind !== currentRemind) {
      update.remind = remind || null;
    }
    const until = remind ? repeatUntil.value : "";
    if (until !== currentUntil) {
      update.remind_until = until || null;
    }
    if (attributionSelect.value !== (entry.attribution || "")) {
      update.attribution = attributionSelect.value || null;
    }
    const author = authorInput.value.trim();
    if (author !== (entry.author || "")) {
      update.author = author || null;
    }
    const sourceValues = sources.values();
    if (sourceValues.join("\n") !== entry.sources.join("\n")) {
      update.sources = sourceValues;
    }
    return update;
  };

  const messageArea = element("div");
  const saveButton = element("button", { type: "submit", class: "primary" }, "Save");
  const save = guardedButton(saveButton, () => (Object.keys(changes()).length ? null : "Nothing changed yet."));
  const sync = () => {
    const entryType = typeSelect.value;
    dueFields.hidden = !hasDueDates(entryType);
    scheduleFields.hidden = !hasSchedules(entryType);
    repeatDetails.hidden = !repeats.input.checked;
    const dropped = [
      currentDue && !hasDueDates(entryType) ? "due date" : null,
      currentRemind && !hasSchedules(entryType) ? "schedule" : null,
    ].filter(Boolean);
    typeWarning.replaceChildren(
      dropped.length ? notice("warning", `Saving removes the ${dropped.join(" and ")}: ${entryType} entries have none.`) : "",
    );
    const wanted = statusSelect.value;
    const unarchived = entry.path.startsWith("archive/") ? entry.path.slice("archive/".length) : entry.path;
    statusHint.textContent =
      wanted === "archived" && entry.status !== "archived"
        ? `Archiving moves it to archive/${entry.path}.`
        : wanted === "active" && entry.status === "archived"
          ? `Making it active moves it back to ${unarchived}.`
          : "";
    save.sync();
  };

  const form = element(
    "form",
    {
      class: "stack",
      novalidate: true,
      onsubmit: (event) => {
        event.preventDefault();
        if (!visibleControlsValid(form)) {
          return;
        }
        busy(saveButton, messageArea, async () => {
          const response = await api("PATCH", `/v1/entries/${entryPathSegments(entry.path)}`, changes());
          setFlash("success", updateSummary("Saved", response));
          navigate(entryHref(response.path));
        }).then(sync);
      },
    },
    element(
      "div",
      { class: "row" },
      labelled("Title", titleInput),
      labelled("Type", typeSelect),
      labelled("Status", element("div", { class: "stack" }, statusSelect, statusHint)),
      labelled("Stale after", staleInput),
    ),
    typeWarning,
    dueFields,
    scheduleFields,
    labelled("Text", bodyInput, "Markdown. Link other entries with [[path/to/entry]]."),
    element(
      "div",
      { class: "row" },
      labelled("Attribution", attributionSelect),
      labelled("Author", authorInput, "Empty for none."),
    ),
    labelled("Sources", sources.element),
    element("div", { class: "actions" }, save.element),
    messageArea,
  );
  // Removing a source is a click, not an input; check again after it.
  for (const kind of ["input", "change", "click"]) {
    form.addEventListener(kind, () => setTimeout(sync));
  }
  sync();
  return form;
}

/** Renames or moves an entry; links to it everywhere follow. */
function entryMover(entry) {
  const archived = entry.status === "archived";
  const pathInput = element("input", {
    type: "text",
    class: "path",
    value: entry.path,
    required: true,
    spellcheck: "false",
    autocomplete: "off",
    "aria-label": "New path",
  });
  const reason = () => {
    const target = pathInput.value.trim();
    if (target === entry.path) {
      return "Type the new path first.";
    }
    if (!ENTRY_PATH_PATTERN.test(target)) {
      return "A path ends in .md and has no spaces.";
    }
    if (target.startsWith("/") || target.split("/").some((segment) => segment === ".." || segment === "." || segment === "")) {
      return "A path stays inside the vault, without empty, . or .. parts.";
    }
    if (target === "index.md") {
      return "index.md is the vault's own page.";
    }
    if (target.startsWith("inbox/")) {
      return "inbox/ holds proposals only.";
    }
    if (archived && !target.startsWith("archive/")) {
      return "An archived entry stays under archive/; make it active (Edit → Status) to bring it back.";
    }
    if (!archived && target.startsWith("archive/")) {
      return "Only archived entries live under archive/; archive it with Edit → Status.";
    }
    return null;
  };
  const messageArea = element("div");
  const moveButton = element("button", { type: "submit", class: "primary" }, "Move");
  const move = guardedButton(moveButton, reason);
  pathInput.addEventListener("input", move.sync);
  move.sync();
  return element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        if (reason()) {
          return;
        }
        busy(moveButton, messageArea, async () => {
          const response = await api("PATCH", `/v1/entries/${entryPathSegments(entry.path)}`, {
            path: pathInput.value.trim(),
          });
          setFlash("success", updateSummary("Moved", response));
          navigate(entryHref(response.path));
        }).then(move.sync);
      },
    },
    labelled("New path", pathInput, "Links to it in other entries are rewritten, and its reminders follow it."),
    element("div", { class: "actions" }, move.element),
    messageArea,
  );
}

/** Deletes an entry; git history keeps it. */
function entryDeleter(entry) {
  const messageArea = element("div");
  const linkedFrom = entry.backlinks.length;
  const deleteButton = element("button", { type: "button", class: "danger" }, "Delete entry");
  deleteButton.addEventListener("click", () => {
    if (!confirm(`Delete ${entry.path}? Git history keeps it, but links to it will lead nowhere.`)) {
      return;
    }
    busy(deleteButton, messageArea, async () => {
      const response = await api("DELETE", `/v1/entries/${entryPathSegments(entry.path)}`);
      const dangling = response.dangling_links_from;
      setFlash(
        dangling.length ? "warning" : "success",
        dangling.length
          ? [
              `Deleted ${response.path}. These entries still link to it, now to nothing: `,
              dangling.map((path, index) => [index ? ", " : "", entryLink(path)]),
              ".",
            ]
          : `Deleted ${response.path}.`,
      );
      navigate(defaultRoute());
    });
  });
  return element(
    "div",
    { class: "stack" },
    element(
      "p",
      { class: "hint" },
      linkedFrom
        ? `${plural(linkedFrom, "entry links", "entries link")} here; those links will lead nowhere. Git history keeps the entry.`
        : "No entry links here. Git history keeps the entry.",
    ),
    element("div", { class: "actions" }, deleteButton),
    messageArea,
  );
}

/**
 * Edit, move and delete for an entry. Proposals are changed in the inbox
 * instead, and the vault's own `index.md` is not an entry the server changes.
 */
function entryManagement(entry) {
  if (entry.status === "inbox" || entry.path.startsWith("inbox/")) {
    return element("p", { class: "hint" }, "This is a proposal: ", element("a", { href: "#/inbox" }, "review it in the inbox"), ".");
  }
  if (entry.path === "index.md") {
    return null;
  }
  return element(
    "section",
    { class: "stack" },
    element("h3", null, "Change this entry"),
    details("Edit", false, entryEditor(entry)),
    details("Move or rename", false, entryMover(entry)),
    details("Delete", false, entryDeleter(entry)),
  );
}

// ---------------------------------------------------------------------------
// Inbox

function inboxEditor(item, reload) {
  const titleInput = element("input", { type: "text", value: item.title || "", required: true, maxlength: 300 });
  const offered = entryTypes().some((definition) => definition.name === item.entry_type);
  // A type the server no longer offers stays selectable only as it is.
  const typeSelect = offered
    ? entryTypeSelect(item.entry_type)
    : select([[item.entry_type, `${item.entry_type} (no longer offered)`], ...entryTypes().map((definition) => [definition.name, definition.name])], item.entry_type);
  const destinationInput = element("input", {
    type: "text",
    value: item.target_path || "",
    class: "path",
    pattern: "[^\\s]+\\.md",
    title: "A path inside the vault ending in .md, not under inbox/ or archive/",
  });
  const staleInput = element("input", { type: "date", value: item.stale_after || "" });
  const bodyInput = element("textarea", { class: "tall", required: true });
  bodyInput.value = item.body;
  const messageArea = element("div");

  const changes = () => {
    const update = {};
    if (titleInput.value.trim() !== (item.title || "")) {
      update.title = titleInput.value.trim();
    }
    if (typeSelect.value !== item.entry_type) {
      update.entry_type = typeSelect.value;
    }
    if (destinationInput.value.trim() && destinationInput.value.trim() !== (item.target_path || "")) {
      update.destination_path = destinationInput.value.trim();
    }
    if (staleInput.value && staleInput.value !== (item.stale_after || "")) {
      update.stale_after = staleInput.value;
    }
    if (bodyInput.value.trimEnd() !== item.body.trimEnd()) {
      update.body = bodyInput.value;
    }
    return update;
  };
  const saveButton = element("button", { type: "button" }, "Save, keep in inbox");
  const acceptButton = element("button", { type: "button", class: "primary" }, "Accept with changes");
  // Saving with nothing changed would be refused, so it is not offered.
  const syncButtons = () => {
    saveButton.disabled = Object.keys(changes()).length === 0;
  };
  for (const control of [titleInput, typeSelect, destinationInput, staleInput, bodyInput]) {
    control.addEventListener("input", syncButtons);
    control.addEventListener("change", syncButtons);
  }
  syncButtons();

  const submitWith = (decision, button) => {
    const form = button.closest(".editor");
    const invalid = [...form.querySelectorAll("input, textarea")].find((control) => !control.checkValidity());
    if (invalid) {
      invalid.reportValidity();
      return;
    }
    busy(button, messageArea, async () => {
      const response = await api("POST", `/v1/inbox/review`, {
        inbox_path: item.path,
        decision,
        ...changes(),
      });
      setFlash(
        "success",
        decision === "accept" ? `Accepted as ${response.final_path}.` : `Saved changes to ${response.final_path}.`,
      );
      reload();
    });
  };
  saveButton.addEventListener("click", () => submitWith("edit", saveButton));
  acceptButton.addEventListener("click", () => submitWith("accept", acceptButton));

  return element(
    "div",
    { class: "editor stack" },
    element("div", { class: "row" }, labelled("Title", titleInput), labelled("Type", typeSelect), labelled("Stale after", staleInput)),
    labelled("Destination path", destinationInput, "Where the entry goes when accepted."),
    labelled("Body", bodyInput),
    element("div", { class: "actions" }, acceptButton, saveButton),
    messageArea,
  );
}

function mergeEditorFor(item, reload) {
  const picker = entryPicker(item.refines || "", { required: true });
  const bodyInput = element("textarea", { class: "tall", placeholder: "Leave empty to append this proposal's text to the entry." });
  const messageArea = element("div");
  const mergeButton = element("button", { type: "submit", class: "primary" }, "Merge");
  const draftButton = element("button", { type: "button" }, "Draft merged text");
  // A draft needs the entry to combine with.
  const syncDraft = () => {
    const ready = picker.input.value.trim() !== "" && picker.input.checkValidity();
    draftButton.disabled = !ready;
    draftButton.title = ready
      ? "The chat model combines both texts; nothing changes until you merge."
      : "Choose the entry to merge into first.";
  };
  picker.input.addEventListener("input", syncDraft);
  picker.input.addEventListener("change", syncDraft);
  syncDraft();
  draftButton.addEventListener("click", () =>
    busy(draftButton, messageArea, async () => {
      messageArea.replaceChildren(spinnerNotice("The model is combining both texts; slow models can take a few minutes…"));
      const draft = await api("POST", `/v1/inbox/merge-draft`, {
        inbox_path: item.path,
        merge_into: picker.input.value.trim(),
      });
      bodyInput.value = draft.body;
      messageArea.replaceChildren(
        notice("info", `Drafted by ${draft.drafted_by}. Check it, edit it if needed, then merge.`),
      );
    }).then(syncDraft),
  );
  return element(
    "form",
    {
      class: "editor stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(mergeButton, messageArea, async () => {
          const response = await api("POST", `/v1/inbox/review`, {
            inbox_path: item.path,
            decision: "merge",
            merge_into: picker.input.value.trim(),
            body: bodyInput.value.trim() ? bodyInput.value : null,
          });
          setFlash("success", `Merged into ${response.final_path}.`);
          reload();
        });
      },
    },
    labelled("Merge into", picker.element, "An existing entry."),
    labelled("Merged text (optional)", bodyInput, "Write it, or let the model draft it."),
    element("div", { class: "actions" }, mergeButton, draftButton),
    messageArea,
  );
}

function inboxCard(item, reload) {
  const messageArea = element("div");
  const editorArea = element("div");
  const toggleEditor = (build) => {
    const open = editorArea.dataset.open === build.name;
    editorArea.replaceChildren();
    editorArea.dataset.open = open ? "" : build.name;
    if (!open) {
      editorArea.append(build(item, reload));
    }
  };
  const decide = (decision, button) =>
    busy(button, messageArea, async () => {
      const response = await api("POST", `/v1/inbox/review`, { inbox_path: item.path, decision });
      setFlash("success", decision === "accept" ? `Accepted as ${response.final_path}.` : "Rejected and archived.");
      reload();
    });

  // Accept never overwrites an entry: when the destination is taken, it is
  // disabled and merging into that entry is offered instead.
  const taken = item.destination_exists ? item.destination : null;
  const mergeItem = taken && !item.refines ? { ...item, refines: taken } : item;
  const openMerge = () => toggleEditor(function mergeEditor(_item, done) {
    return mergeEditorFor(mergeItem, done);
  });
  const acceptButton = element(
    "button",
    { type: "button", class: "primary small", disabled: Boolean(taken), title: taken ? `An entry already exists at ${taken}` : null },
    "Accept",
  );
  acceptButton.addEventListener("click", () => decide("accept", acceptButton));
  const rejectButton = element("button", { type: "button", class: "danger small" }, "Reject");
  rejectButton.addEventListener("click", () => {
    if (confirm(`Reject “${item.title || item.path}”? It moves to the archive.`)) {
      decide("reject", rejectButton);
    }
  });

  const confidence = typeof item.confidence === "number" ? `${Math.round(item.confidence * 100)}% sure` : null;
  return element(
    "article",
    { class: "card" },
    element("h3", null, item.title || item.path),
    element(
      "div",
      { class: "meta" },
      badge(item.entry_type, "accent"),
      attributionBadge(item.attribution),
      item.due ? badge(`due ${item.due}`, daysFromToday(item.due) < 0 ? "danger" : "") : null,
      confidence ? element("span", null, confidence) : null,
      item.speaker ? element("span", null, `said by ${item.speaker}`) : null,
      item.extracted_by ? element("span", null, `extracted by ${item.extracted_by}`) : item.author ? element("span", null, `from ${item.author}`) : null,
    ),
    element(
      "div",
      { class: "meta" },
      element("span", { class: "path" }, item.destination ? `→ ${item.destination}` : item.path),
    ),
    taken
      ? notice(
          "warning",
          "An entry already exists at ",
          entryLink(taken),
          ". Accept would not overwrite it: merge this proposal into it, or choose another path with Edit.",
          " ",
          element("button", { type: "button", class: "small", onclick: openMerge }, "Merge into it"),
        )
      : null,
    item.conflicts_with.length
      ? notice(
          "error",
          "Contradicts ",
          item.conflicts_with.map((path, index) => [index ? ", " : "", entryLink(path)]),
          ". Accepting marks both as contested.",
        )
      : null,
    item.refines
      ? notice("warning", "Adds to ", entryLink(item.refines), ". Consider merging instead of accepting.")
      : null,
    item.conflict_check_pending ? notice("info", "Still being compared with related entries; refresh to see whether it contradicts or adds to one.") : null,
    item.quotes.length
      ? element(
          "div",
          { class: "quotes" },
          item.quotes.map((quote) => element("blockquote", null, `“${quote}”`)),
        )
      : null,
    renderMarkdown(item.body),
    item.sources.length
      ? element("div", { class: "meta" }, "Sources: ", item.sources.map((source) => element("span", { class: "path" }, source)))
      : null,
    element(
      "div",
      { class: "actions" },
      acceptButton,
      element("button", { type: "button", class: "small", onclick: () => toggleEditor(inboxEditor) }, "Edit…"),
      element("button", { type: "button", class: "small", onclick: openMerge }, "Merge…"),
      rejectButton,
    ),
    messageArea,
    editorArea,
  );
}

async function inboxView(route) {
  const list = element("div", null, spinnerNotice("Loading the inbox…"));
  const reading = element("div");
  const view = element(
    "div",
    null,
    viewHeader("Inbox", "Proposals wait here until you accept, edit, merge or reject them."),
    reading,
    list,
  );
  const [response, unfinished] = await Promise.all([
    api("GET", `/v1/inbox?limit=${PAGE_SIZE}&offset=${offsetFrom(route)}`),
    unfinishedIngestJobs(),
  ]);
  if (unfinished.length) {
    reading.append(
      notice(
        "info",
        `${unfinished.length === 1 ? "One of your sources is" : `${unfinished.length} of your sources are`} being read; proposals appear here as each part is read. `,
        element("button", { type: "button", class: "small", onclick: () => render() }, "Refresh"),
        " ",
        element("a", { href: "#/ingest" }, "See progress"),
      ),
    );
  }
  list.replaceChildren();
  if (!response.items.length && !response.page.offset) {
    list.append(emptyState("The inbox is empty."));
  }
  const reload = () => render();
  for (const item of response.items) {
    list.append(inboxCard(item, reload));
  }
  list.append(...[pager(response.page, response.items.length)].filter(Boolean));
  return view;
}

/** Queued and running ingest jobs; none when they cannot be listed. */
async function unfinishedIngestJobs() {
  try {
    const listing = await api("GET", "/v1/ingest/jobs?limit=100");
    return listing.jobs.filter((job) => job.state === "queued" || job.state === "running");
  } catch {
    return [];
  }
}

// ---------------------------------------------------------------------------
// Commitments

async function commitmentsView(route) {
  const completed = checkbox("Done", route.query.has("completed"));
  const inbox = checkbox("Inbox", route.query.has("inbox"));
  const archived = checkbox("Archived", route.query.has("archived"));
  const applyFilters = () =>
    navigate(
      routeHref("commitments", {
        completed: completed.input.checked,
        inbox: inbox.input.checked,
        archived: archived.input.checked,
      }),
    );
  for (const control of [completed.input, inbox.input, archived.input]) {
    control.addEventListener("change", applyFilters);
  }
  const list = element("div", null, spinnerNotice("Loading commitments…"));
  const view = element(
    "div",
    null,
    viewHeader("Commitments", "Open commitments, soonest due first."),
    element("div", { class: "filters" }, element("span", { class: "hint" }, "Also show:"), completed.label, inbox.label, archived.label),
    list,
  );

  const parameters = new URLSearchParams();
  for (const [flag, name] of [
    ["completed", "include_completed"],
    ["inbox", "include_inbox"],
    ["archived", "include_archived"],
  ]) {
    if (route.query.has(flag)) {
      parameters.set(name, "true");
    }
  }
  parameters.set("limit", String(PAGE_SIZE));
  parameters.set("offset", String(offsetFrom(route)));
  const response = await api("GET", `/v1/commitments?${parameters}`);
  list.replaceChildren();
  if (!response.commitments.length && !response.page.offset) {
    list.append(emptyState("No open commitments."));
  }
  for (const commitment of response.commitments) {
    const messageArea = element("div");
    const relative = commitment.due ? relativeDay(commitment.due) : null;
    const done = Boolean(commitment.completed);
    const live = !["inbox", "archived"].includes(commitment.status);
    list.append(
      element(
        "article",
        { class: done ? "card commitment done" : "card commitment" },
        element(
          "div",
          { class: `due ${done || !relative ? "" : relative.tone}` },
          element("strong", null, commitment.due || "no date"),
          relative && !done ? element("small", null, relative.text) : null,
        ),
        element(
          "div",
          null,
          element("h3", null, entryLink(commitment.path, commitment.title || commitment.path)),
          element(
            "div",
            { class: "meta" },
            commitment.status !== "active" ? statusBadge(commitment.status) : null,
            done ? badge(`done ${commitment.completed}`, "success") : null,
          ),
          messageArea,
        ),
        live ? completionButton(commitment.path, commitment.completed, messageArea) : element("span"),
      ),
    );
  }
  list.append(...[pager(response.page, response.commitments.length)].filter(Boolean));
  return view;
}

// ---------------------------------------------------------------------------
// Remember

function proposalResult(response) {
  if (response.outcome === "duplicate") {
    return notice(
      "warning",
      "Not added: ",
      response.duplicate_of ? entryLink(response.duplicate_of) : "an existing entry",
      " already says this.",
    );
  }
  return element(
    "div",
    null,
    notice(
      "success",
      "Queued for review at ",
      element("span", { class: "path" }, response.inbox_path),
      ". ",
      element("a", { href: "#/inbox" }, "Open the inbox"),
    ),
    response.conflicts_with.length
      ? notice("error", "It contradicts ", response.conflicts_with.map((path, index) => [index ? ", " : "", entryLink(path)]), ".")
      : null,
    response.refines ? notice("warning", "It adds to ", entryLink(response.refines), "; you may want to merge it.") : null,
    response.conflict_check_pending ? notice("info", "It is being compared with related entries in the background; the inbox will show if it contradicts or adds to one.") : null,
    response.warnings.map((warning) => notice("warning", warning)),
  );
}

function rememberView() {
  const typeSelect = entryTypeSelect((entryTypes().find((definition) => definition.due_dates) || entryTypes()[0] || {}).name);
  const typeHint = element("span", { class: "hint" });
  const titleInput = element("input", { type: "text", required: true, maxlength: 300 });
  const bodyInput = element("textarea", { required: true });
  const dueInput = element("input", { type: "date" });
  // Types with schedules: a repeating reminder, read in the owner's time zone.
  const repeats = checkbox("Remind on a schedule", false);
  const repeatBuilder = scheduleBuilder();
  const repeatUntil = element("input", { type: "date", "aria-label": "Until" });
  const repeatDetails = element("div", { class: "stack" }, repeatBuilder.element, labelled("Until", repeatUntil, "Optional; no reminders after this date."));
  const scheduleFields = element("div", { class: "stack" }, repeats.label, repeatDetails);
  const syncRepeat = () => {
    repeatDetails.hidden = !repeats.input.checked;
  };
  repeats.input.addEventListener("change", syncRepeat);
  syncRepeat();
  const commitmentFields = element("div", { class: "row" }, labelled("Due", dueInput));
  const staleInput = element("input", { type: "date" });
  const attributionSelect = select(
    [["", "Default"], ...Object.entries(ATTRIBUTIONS)],
    "",
  );
  const sources = listEditor([], "https://…, meeting 2026-12-01", "Add source");
  const targetInput = element("input", {
    type: "text",
    class: "path",
    placeholder: "Chosen from the type and title",
    pattern: "[^\\s]+\\.md",
    title: "A path inside the vault ending in .md",
  });

  // A due date exists only for types with due dates.
  const syncType = () => {
    const definition = entryTypes().find((candidate) => candidate.name === typeSelect.value);
    typeHint.textContent = definition ? definition.description : "";
    commitmentFields.hidden = !hasDueDates(typeSelect.value);
    scheduleFields.hidden = !hasSchedules(typeSelect.value);
  };
  typeSelect.addEventListener("change", syncType);
  syncType();

  const result = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Propose");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, result, async () => {
          const isCommitment = hasDueDates(typeSelect.value);
          const response = await api("POST", "/v1/inbox", {
            entry_type: typeSelect.value,
            title: titleInput.value.trim(),
            body: bodyInput.value,
            attribution: attributionSelect.value || null,
            sources: sources.values(),
            target_path: targetInput.value.trim() || null,
            stale_after: staleInput.value || null,
            due: isCommitment && dueInput.value ? dueInput.value : null,
            ...(hasSchedules(typeSelect.value) && repeats.input.checked
              ? { remind: repeatBuilder.value(), ...(repeatUntil.value ? { remind_until: repeatUntil.value } : {}) }
              : {}),
          });
          result.replaceChildren(proposalResult(response));
          if (response.outcome === "proposed") {
            titleInput.value = "";
            bodyInput.value = "";
            dueInput.value = "";
          }
        });
      },
    },
    element(
      "div",
      { class: "row" },
      labelled("Type", element("div", { class: "stack" }, typeSelect, typeHint)),
    ),
    commitmentFields,
    scheduleFields,
    labelled("Title", titleInput),
    labelled("Text", bodyInput, "Markdown. Link other entries with [[path/to/entry]], such as [[people/sam]]."),
    element(
      "details",
      null,
      element("summary", null, "More options"),
      element(
        "div",
        { class: "stack" },
        element("div", { class: "row" }, labelled("Attribution", attributionSelect), labelled("Stale after", staleInput)),
        labelled("Sources", sources.element),
        labelled("Path", targetInput),
      ),
    ),
    element("div", { class: "actions" }, submit),
  );
  return element(
    "div",
    null,
    viewHeader("Remember", "Write something down. It goes to the inbox for review."),
    form,
    result,
  );
}

// ---------------------------------------------------------------------------
// Assistant

/** The turns to send: the newest `MAX_CONVERSATION_TURNS`, starting with the owner's. */
function conversationMessages(turns) {
  const messages = turns
    .filter((turn) => turn.text.trim())
    .map((turn) => ({ role: turn.role, text: turn.text }))
    .slice(-MAX_CONVERSATION_TURNS);
  while (messages.length && messages[0].role !== "user") {
    messages.shift();
  }
  return messages;
}

/** "used: search, remember", marking the tool calls that failed. */
function toolsUsed(actions) {
  if (!actions || !actions.length) {
    return null;
  }
  return element(
    "p",
    { class: "turn-tools" },
    "used: ",
    actions.map((action, index) => [
      index ? ", " : "",
      action.ok
        ? action.tool
        : element("span", { class: "failed", title: action.error || "failed" }, `${action.tool} (failed)`),
    ]),
  );
}

function conversationTurn(turn) {
  const isOwner = turn.role === "user";
  return element(
    "div",
    { class: isOwner ? "turn owner" : "turn assistant" },
    element("p", { class: "turn-who" }, isOwner ? "You" : "Assistant"),
    // Plain text, never Markdown: line breaks are kept by CSS.
    element("div", { class: "turn-text" }, turn.text),
    isOwner ? null : toolsUsed(turn.actions),
  );
}

function assistantView() {
  const conversation = state.conversation;
  const list = element("div", { class: "conversation", "aria-live": "polite" });
  const input = element("textarea", {
    class: "composer",
    placeholder: "Ask about what you know, or tell it something to remember.",
    value: conversation.draft,
    autofocus: true,
  });
  const sendButton = element("button", { type: "submit", class: "primary" }, "Send");
  const send = guardedButton(sendButton, () =>
    conversation.pending ? "Waiting for the answer." : input.value.trim() ? null : "Write a message first.",
  );
  const restart = element("button", { type: "button" }, "New conversation");
  const messageArea = element("div");

  const paint = () => {
    list.replaceChildren(
      conversation.turns.length || conversation.pending
        ? conversation.turns.map(conversationTurn)
        : emptyState("No messages yet. The assistant searches your vault to answer, and anything it writes down goes to the inbox for review."),
      conversation.pending ? spinnerNotice("Thinking…") : null,
    );
    send.sync();
    const empty = !conversation.turns.length && !conversation.pending;
    restart.disabled = empty;
    restart.title = empty ? "The conversation is empty." : "";
    messageArea.replaceChildren(...(conversation.error ? [errorNotice(conversation.error)] : []));
    const last = list.lastElementChild;
    if (last && list.isConnected) {
      last.scrollIntoView({ block: "nearest" });
    }
  };
  conversation.view = { paint, input };

  const submit = async () => {
    const text = input.value.trim();
    if (!text || conversation.pending) {
      return;
    }
    const generation = conversation.generation;
    const ownerTurn = { role: "user", text };
    conversation.pending = true;
    conversation.error = null;
    paint();
    try {
      const response = await api("POST", "/v1/converse", {
        messages: conversationMessages([...conversation.turns, ownerTurn]),
      });
      if (generation === conversation.generation) {
        conversation.turns.push(ownerTurn, { role: "assistant", text: response.reply, actions: response.actions });
        conversation.draft = "";
        // The view may have been opened again while waiting.
        conversation.view.input.value = "";
      }
    } catch (error) {
      // The failed turn is not kept; the owner's text stays in the box.
      if (generation === conversation.generation) {
        conversation.error = error;
      }
    } finally {
      if (generation === conversation.generation) {
        conversation.pending = false;
        conversation.view.paint();
      }
    }
  };

  input.addEventListener("input", () => {
    conversation.draft = input.value;
    send.sync();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      submit();
    }
  });
  restart.addEventListener("click", () => {
    // A late answer to the old conversation is dropped.
    conversation.generation += 1;
    conversation.turns = [];
    conversation.pending = false;
    conversation.error = null;
    paint();
    input.focus();
  });

  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        submit();
      },
    },
    labelled("Message", input, "Enter sends; Shift+Enter starts a new line."),
    element("div", { class: "actions" }, send.element, restart),
  );
  paint();
  return element(
    "div",
    null,
    viewHeader("Assistant", "Talk with a model that searches your vault and proposes entries. The conversation lasts until you reload the page."),
    list,
    form,
    messageArea,
  );
}

// ---------------------------------------------------------------------------
// Ingest

function ingestReport(report) {
  const parts = [];
  if (report.already_ingested) {
    parts.push(notice("info", "This exact source was ingested before; nothing new was extracted. Tick “Extract again” to force it."));
  }
  if (report.stopped_after !== null && report.stopped_after !== undefined) {
    parts.push(
      notice(
        "warning",
        `Stopped after ${report.stopped_after} of ${report.parts} part${report.parts === 1 ? "" : "s"}; what they proposed stays in the inbox. To read the rest, ingest the source again with “Extract again”: what was found already is recognised as a duplicate.`,
      ),
    );
  }
  if (report.proposed.length) {
    parts.push(
      notice(
        "success",
        `${report.proposed.length} proposal${report.proposed.length === 1 ? "" : "s"} added to the inbox. `,
        element("a", { href: "#/inbox" }, "Review them"),
      ),
      element(
        "ul",
        null,
        report.proposed.map((proposal) =>
          element(
            "li",
            null,
            proposal.title,
            " ",
            badge(proposal.entry_type, "accent"),
            " ",
            proposal.conflicts_with.length ? badge("contradicts existing", "danger") : null,
            proposal.refines ? badge("adds to existing", "warning") : null,
          ),
        ),
      ),
    );
  } else if (!report.already_ingested) {
    parts.push(notice("info", "No new knowledge was found in this source."));
  }
  if (report.duplicates.length) {
    parts.push(
      element("h4", null, "Already known"),
      element(
        "ul",
        null,
        report.duplicates.map((duplicate) =>
          element("li", null, duplicate.title, " — ", entryLink(duplicate.existing_path)),
        ),
      ),
    );
  }
  if (report.rejected.length) {
    parts.push(
      element("h4", null, "Dropped"),
      element(
        "ul",
        null,
        report.rejected.map((rejected) =>
          element("li", null, rejected.title ? `${rejected.title}: ` : "", rejected.reason, ` (part ${rejected.part})`),
        ),
      ),
    );
  }
  for (const warning of report.warnings) {
    parts.push(notice("warning", warning));
  }
  return element("div", { class: "card" }, parts);
}

/** The largest file the server reads. */
const MAX_INGEST_FILE_BYTES = 25 * 1024 * 1024;
/** File names the server takes as audio (transcribed with the `transcribe` route). */
const AUDIO_FILE_NAME = /\.(ogg|oga|opus|mp3|m4a|wav|webm|flac|aac|mp4)$/i;
/** How the server read a file (`read_as`). */
const FILE_READ_AS = {
  text: "plain text",
  markdown: "Markdown",
  chat_json: "a chat transcript (JSON)",
  pdf: "PDF (text pulled out)",
  docx: "DOCX (text pulled out)",
  audio: "audio (transcribed)",
};
/** Transcripts longer than this are folded away. */
const SHORT_TRANSCRIPT_CHARACTERS = 400;

function formatFileSize(bytes) {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  }
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

function isAudioFile(file) {
  return AUDIO_FILE_NAME.test(file.name) || /^audio\//i.test(file.type || "");
}

/** What the server made of an uploaded file: how it was read and, for audio, what was heard. */
function fileReadSummary(response) {
  const parts = [
    element(
      "div",
      { class: "meta" },
      element("span", null, `Read as ${FILE_READ_AS[response.read_as] || response.read_as}`),
      response.transcribed_by ? element("span", null, "transcribed by ", element("span", { class: "path" }, response.transcribed_by)) : null,
    ),
  ];
  if (typeof response.transcript === "string") {
    const text = response.transcript.trim() ? response.transcript : "(nothing was heard)";
    const body = element("p", { class: "transcript" }, text);
    parts.push(text.length > SHORT_TRANSCRIPT_CHARACTERS ? details("Transcript", false, body) : body);
  }
  return parts;
}

function ingestView() {
  const formats = [
    ["text", "Plain text"],
    ["markdown", "Markdown"],
    ["chat-json", "Chat transcript (JSON)"],
  ];
  const fileInput = element("input", { type: "file", multiple: true });
  const fileList = element("ul", { class: "plain" });
  // Each chosen file, with the reason it will not be sent when it is too large.
  let chosenFiles = [];
  const renderFiles = () => {
    fileList.replaceChildren(
      ...chosenFiles.map((chosen, index) => {
        const remove = element("button", { type: "button", class: "small", "aria-label": `Remove ${chosen.file.name}` }, "×");
        remove.addEventListener("click", () => {
          chosenFiles.splice(index, 1);
          renderFiles();
        });
        return element(
          "li",
          { class: "row-inline" },
          element("span", { class: "path" }, `${chosen.file.name} (${formatFileSize(chosen.file.size)})`),
          chosen.refusal ? badge("skipped", "danger") : null,
          chosen.refusal ? element("span", { class: "hint" }, chosen.refusal) : null,
          remove,
        );
      }),
    );
  };
  fileInput.addEventListener("change", () => {
    for (const file of fileInput.files) {
      if (!chosenFiles.some((chosen) => chosen.file.name === file.name && chosen.file.size === file.size)) {
        const refusal =
          file.size > MAX_INGEST_FILE_BYTES
            ? `${formatFileSize(file.size)} is over the 25 MiB a file may have; it will not be sent.`
            : null;
        chosenFiles.push({ file, refusal });
      }
    }
    fileInput.value = "";
    renderFiles();
  });

  const pastedFormat = select(formats, "text", { "aria-label": "Format of the pasted text" });
  const contentInput = element("textarea", { class: "tall", placeholder: "Paste notes, an email, a chat log… (or choose files above)" });
  const kindInput = element("input", { type: "text", value: "web", required: true });
  const referenceInput = element("input", { type: "text", placeholder: `pasted ${localToday()}` });
  const owners = listEditor([], "A name you go by in the source", "Add name");
  const capturedInput = element("input", { type: "datetime-local" });
  const force = checkbox("Extract again even if this exact text was ingested before", false);

  const result = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Extract");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, result, async () => {
          const files = chosenFiles.filter((chosen) => !chosen.refusal).map((chosen) => chosen.file);
          const pasted = contentInput.value.trim() !== "";
          if (!files.length && !pasted) {
            throw new Error(
              chosenFiles.length
                ? "Every chosen file is over 25 MiB, so nothing would be sent. Choose smaller files or paste text."
                : "Choose files or paste text first.",
            );
          }
          const sourceKind = kindInput.value.trim() || "web";
          const capturedAt = capturedInput.value ? new Date(capturedInput.value).toISOString() : null;
          // Each source is queued at once; the server reads them in the
          // background, and the job list below follows them.
          result.replaceChildren();
          let queued = 0;
          // Files go as they are: the server reads text, Markdown and chat
          // JSON, pulls the text out of PDF and DOCX, transcribes audio, and
          // refuses anything else.
          for (const file of files) {
            const heading = element("h4", null, file.name);
            const section = element("div", { class: "stack" }, heading, spinnerNotice(isAudioFile(file) ? `Sending and transcribing ${file.name}…` : `Sending ${file.name}…`));
            result.append(section);
            const query = new URLSearchParams({ file_name: file.name, source_kind: sourceKind, source_reference: file.name });
            if (capturedAt) {
              query.set("captured_at", capturedAt);
            }
            if (force.input.checked) {
              query.set("force", "true");
            }
            try {
              const response = await apiUpload(`/v1/ingest/file?${query}`, file);
              section.replaceChildren(heading, ...fileReadSummary(response));
              queued += 1;
            } catch (error) {
              const routeHint =
                error instanceof ApiError && error.status === 503 && isAudioFile(file)
                  ? notice("info", "Route ", element("code", null, "transcribe"), " in Administration → Models to read voice notes.")
                  : null;
              section.replaceChildren(...[heading, errorNotice(error), routeHint].filter(Boolean));
            }
          }
          if (pasted) {
            try {
              await api("POST", "/v1/ingest", {
                source_kind: sourceKind,
                source_reference: referenceInput.value.trim() || `pasted ${localToday()}`,
                format: pastedFormat.value,
                content: contentInput.value,
                owner_names: owners.values(),
                captured_at: capturedAt,
                force: force.input.checked,
              });
              queued += 1;
            } catch (error) {
              result.append(element("h4", null, "Pasted text"), errorNotice(error));
            }
          }
          if (queued) {
            result.prepend(notice("success", `Queued ${queued} source${queued === 1 ? "" : "s"}. They are read in the background: you can leave this page.`));
            contentInput.value = "";
          }
          chosenFiles = [];
          renderFiles();
          jobs.refresh();
        });
      },
    },
    labelled(
      "Files",
      element("div", { class: "stack" }, fileInput, fileList),
      "Choose one or more; each is ingested on its own. Text, Markdown, chat JSON, PDF, DOCX and audio (voice notes, recordings; transcribed with the `transcribe` model route); other files are refused. At most 25 MiB each.",
    ),
    labelled("Or paste text", element("div", { class: "stack" }, contentInput, pastedFormat), "Secrets such as API keys are refused before anything is stored."),
    element(
      "details",
      null,
      element("summary", null, "Provenance"),
      element(
        "div",
        { class: "stack" },
        element("div", { class: "row" }, labelled("Source kind", kindInput), labelled("Reference for pasted text", referenceInput)),
        labelled("Your names", owners.element, "Besides the owner names set in Admin; used to tell your statements from others'. Pasted text only: files use the owner names."),
        labelled("Written at", capturedInput, "When the material was written; dates such as “tomorrow” in it are read from then. Default: now."),
        force.label,
      ),
    ),
    element("div", { class: "actions" }, submit),
  );
  const jobs = ingestJobsCard();
  return element(
    "div",
    null,
    viewHeader("Ingest", "Archive sources and let the model propose entries from them, in the background. Each proposal quotes its source."),
    form,
    result,
    jobs.element,
  );
}

const JOB_STATE_TONE = { queued: "", running: "accent", done: "success", failed: "danger", cancelled: "warning" };

/** Your ingest jobs, newest first, following unfinished ones until they end or you leave. */
function ingestJobsCard() {
  const list = element("div");
  const container = element("section", { class: "stack" }, element("h3", null, "Your ingest jobs"), list);
  let offset = 0;
  let timer = null;
  const refresh = async () => {
    clearTimeout(timer);
    if (!state.session) {
      return;
    }
    let listing;
    try {
      listing = await api("GET", `/v1/ingest/jobs?limit=${PAGE_SIZE}&offset=${offset}`);
    } catch (error) {
      list.replaceChildren(errorNotice(error));
      return;
    }
    if (!listing.jobs.length && !offset) {
      list.replaceChildren(emptyState("Nothing ingested yet."));
      return;
    }
    list.replaceChildren(
      ...listing.jobs.map(jobCard),
      ...[
        pageControls(
          listing.page.offset,
          listing.jobs.length,
          listing.page.offset > 0,
          listing.page.next_offset !== null && listing.page.next_offset !== undefined,
          () => {
            offset = Math.max(0, offset - listing.page.limit);
            refresh();
          },
          () => {
            offset = listing.page.next_offset;
            refresh();
          },
        ),
      ].filter(Boolean),
    );
    // Unfinished jobs are followed while this page is shown.
    if (listing.jobs.some((job) => job.state === "queued" || job.state === "running")) {
      timer = setTimeout(() => {
        if (container.isConnected) {
          refresh();
        }
      }, 2000);
    }
  };
  const jobCard = (job) => {
    const messageArea = element("div");
    const progress =
      job.state === "running" && job.parts_total
        ? element("div", { class: "meta" }, element("progress", { max: job.parts_total, value: job.parts_done }), `part ${Math.min(job.parts_done + 1, job.parts_total)} of ${job.parts_total}`)
        : null;
    const cancel =
      job.state === "queued" || (job.state === "running" && !job.cancel_requested)
        ? element(
            "button",
            {
              type: "button",
              class: "small danger",
              onclick: (event) =>
                busy(event.target, messageArea, async () => {
                  await api("DELETE", `/v1/ingest/jobs/${encodeURIComponent(job.job_id)}`);
                  refresh();
                }),
            },
            job.state === "queued" ? "Cancel" : "Stop after this part",
          )
        : null;
    const proposed = job.report ? job.report.proposed.length : 0;
    return element(
      "article",
      { class: "card" },
      element("h3", null, job.source_reference),
      element(
        "div",
        { class: "meta" },
        badge(job.state, JOB_STATE_TONE[job.state]),
        element("span", null, `queued ${formatTimestamp(job.created_at)}`),
        job.report && !job.report.already_ingested ? element("span", null, `${proposed} proposed`) : null,
        job.cancel_requested && job.state === "running" ? element("span", null, "stopping after this part") : null,
      ),
      progress,
      job.error ? errorNotice(new Error(job.error)) : null,
      job.report ? details("Report", false, ingestReport(job.report)) : null,
      messageArea,
      cancel ? element("div", { class: "actions" }, cancel) : null,
    );
  };
  refresh();
  return { element: container, refresh };
}

// ---------------------------------------------------------------------------
// Reminders

function reminderKindText(reminder) {
  switch (reminder.kind) {
    case "upcoming":
      return reminder.days_until_due === 1 ? "Due tomorrow" : `Due in ${reminder.days_until_due} days`;
    case "due_today":
      return "Due today";
    case "overdue":
      return reminder.days_overdue === 1 ? "1 day overdue" : `${reminder.days_overdue} days overdue`;
    case "scheduled":
      return "Scheduled";
    case "manual":
      return "Reminder";
    default:
      return reminder.kind;
  }
}

const WEEKDAY_CHOICES = [
  ["MON", "Monday"],
  ["TUE", "Tuesday"],
  ["WED", "Wednesday"],
  ["THU", "Thursday"],
  ["FRI", "Friday"],
  ["SAT", "Saturday"],
  ["SUN", "Sunday"],
];

/** A repeating schedule built from choices, or a cron line typed by hand. `value()` is the cron line. */
function scheduleBuilder(initialCron) {
  const kind = select(
    [
      ["daily", "Every day"],
      ["weekdays", "Every weekday (Mon–Fri)"],
      ["weekly", "Every week on…"],
      ["monthly", "Every month on day…"],
      ["custom", "Custom (cron)"],
    ],
    initialCron ? "custom" : "daily",
    { "aria-label": "Repeat" },
  );
  const time = element("input", { type: "time", value: "09:00", required: true, "aria-label": "Time" });
  const weekday = select(WEEKDAY_CHOICES, "MON", { "aria-label": "Weekday" });
  const monthDay = numberInput(1, { min: 1, max: 28, "aria-label": "Day of month" });
  const custom = textInput(initialCron || "", { placeholder: "45 9 * * MON-FRI", "aria-label": "Cron schedule", maxlength: 100 });
  const hint = element("span", { class: "hint" });
  const weekdayLabel = labelled("On", weekday);
  const monthDayLabel = labelled("Day", monthDay, "1 to 28, so every month has it.");
  const timeLabel = labelled("Time", time);
  const customLabel = labelled("Schedule", custom, "minute hour day-of-month month day-of-week, such as 45 9 * * MON-FRI.");
  const sync = () => {
    weekdayLabel.hidden = kind.value !== "weekly";
    monthDayLabel.hidden = kind.value !== "monthly";
    timeLabel.hidden = kind.value === "custom";
    customLabel.hidden = kind.value !== "custom";
    custom.required = kind.value === "custom";
    time.required = kind.value !== "custom";
  };
  kind.addEventListener("change", sync);
  sync();
  const value = () => {
    if (kind.value === "custom") {
      return custom.value.trim();
    }
    const [hour, minute] = time.value.split(":").map(Number);
    const at = `${minute} ${hour}`;
    switch (kind.value) {
      case "weekdays":
        return `${at} * * MON-FRI`;
      case "weekly":
        return `${at} * * ${weekday.value}`;
      case "monthly":
        return `${at} ${monthDay.value} * *`;
      default:
        return `${at} * * *`;
    }
  };
  return {
    element: element("div", { class: "row" }, labelled("Repeat", kind), timeLabel, weekdayLabel, monthDayLabel, customLabel, hint),
    value,
  };
}

/** Set a reminder: after a wait, at a time, or on a schedule; optionally about an entry. */
function setReminderCard() {
  const message = textInput("", { required: true, maxlength: 300, placeholder: "Check the oven", "aria-label": "Message" });
  const when = select(
    [
      ["in", "After a wait"],
      ["at", "At a time"],
      ["repeat", "Repeating"],
    ],
    "in",
    { "aria-label": "When" },
  );
  const wait = textInput("10m", { required: true, pattern: "(\\d+[mhdw])+", placeholder: "10m, 1h30m, 2d", "aria-label": "Wait" });
  const quick = element(
    "div",
    { class: "actions" },
    [["10m", "10 min"], ["30m", "30 min"], ["1h", "1 hour"], ["3h", "3 hours"], ["1d", "1 day"]].map(([value, text]) =>
      element("button", { type: "button", class: "small", onclick: () => (wait.value = value) }, text),
    ),
  );
  const at = element("input", { type: "datetime-local", "aria-label": "At" });
  const repeat = scheduleBuilder();
  const picker = entryPicker("", { "aria-label": "Entry", required: false });
  const waitPart = element("div", { class: "stack" }, labelled("Wait", wait, "Minutes m, hours h, days d, weeks w."), quick);
  const atPart = labelled("At", at, "Your browser's time zone.");
  const sync = () => {
    waitPart.hidden = when.value !== "in";
    wait.required = when.value === "in";
    atPart.hidden = when.value !== "at";
    at.required = when.value === "at";
    repeat.element.hidden = when.value !== "repeat";
  };
  when.addEventListener("change", sync);
  sync();
  const browserZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const result = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Set reminder");
  const form = element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, result, async () => {
          const body = { message: message.value.trim() };
          if (when.value === "in") {
            body.in = wait.value.trim();
          } else if (when.value === "at") {
            body.at = at.value;
            body.timezone = browserZone;
          } else {
            body.cron = repeat.value();
            body.timezone = browserZone;
          }
          const path = picker.input.value.trim();
          if (path) {
            body.link = path;
          }
          const view = await api("POST", "/v1/reminders", body);
          setFlash("success", `Reminder set for ${formatTimestamp(view.next_fire_at)}.`);
          render();
        });
      },
    },
    labelled("Message", message),
    labelled("When", when),
    waitPart,
    atPart,
    repeat.element,
    details("About an entry", false, labelled("Entry", picker.element)),
    element("div", { class: "actions" }, submit),
    result,
  );
  return sectionCard("Set a reminder", "For you; delivered on your reminder channels.", form);
}

/** One reminder link, if it is about an entry. */
function reminderEntryLink(link, text) {
  if (!link) {
    return text;
  }
  return entryLink(linkTargetPath(link), text);
}

async function remindersView(route) {
  const [response, upcoming] = await Promise.all([
    api("GET", `/v1/reminders?limit=${PAGE_SIZE}&offset=${offsetFrom(route)}`),
    api("GET", `/v1/reminders/upcoming?limit=${PAGE_SIZE}&offset=${offsetFrom(route, "upcoming_offset")}`),
  ]);

  const coming = element("div");
  if (!upcoming.reminders.length && !upcoming.page.offset) {
    coming.append(emptyState("Nothing set. Reminders you set, and routines with a schedule, show here before they fire."));
  }
  for (const reminder of upcoming.reminders) {
    const messageArea = element("div");
    const cancel = reminder.reminder_id
      ? element(
          "button",
          {
            type: "button",
            class: "small danger",
            onclick: (event) =>
              busy(event.target, messageArea, async () => {
                await api("DELETE", `/v1/reminders/upcoming/${encodeURIComponent(reminder.reminder_id)}`);
                setFlash("success", "Reminder cancelled.");
                render();
              }),
          },
          "Cancel",
        )
      : null;
    coming.append(
      element(
        "article",
        { class: "card" },
        element("h3", null, reminderEntryLink(reminder.link, reminder.title)),
        element(
          "div",
          { class: "meta" },
          badge(reminder.source === "set" ? "set" : "routine", "accent"),
          element("span", null, formatTimestamp(reminder.next_fire_at)),
          reminder.repeat !== "once" ? element("span", { class: "path" }, reminder.repeat) : null,
        ),
        messageArea,
        cancel ? element("div", { class: "actions" }, cancel) : null,
      ),
    );
  }
  coming.append(...[pager(upcoming.page, upcoming.reminders.length, "upcoming_offset")].filter(Boolean));

  const list = element("div");
  if (!response.reminders.length && !response.page.offset) {
    list.append(emptyState("Nothing sent yet."));
  }
  const deliveryTone = { delivered: "success", pending: "", failed: "warning", abandoned: "danger" };
  for (const reminder of response.reminders) {
    const messageArea = element("div");
    const link = reminder.entry_path || null;
    const act = (path, body, text) =>
      element(
        "button",
        {
          type: "button",
          class: "small",
          onclick: (event) =>
            busy(event.target, messageArea, async () => {
              await api("POST", `/v1/reminders/${encodeURIComponent(reminder.event_id)}/${path}`, body);
              setFlash("success", text);
              render();
            }),
        },
        path === "snooze" ? "Snooze 10 min" : "Done",
      );
    list.append(
      element(
        "article",
        { class: reminder.done_at ? "card done" : "card" },
        element("h3", null, reminderEntryLink(link, reminder.title)),
        element(
          "div",
          { class: "meta" },
          badge(reminderKindText(reminder), reminder.kind === "overdue" ? "danger" : reminder.kind === "due_today" ? "warning" : "accent"),
          reminder.due ? element("span", null, `due ${reminder.due}`) : null,
          element("span", null, `sent ${formatTimestamp(reminder.created_at)}`),
          reminder.done_at ? badge("done", "success") : null,
        ),
        reminder.deliveries.length
          ? element(
              "div",
              { class: "meta" },
              reminder.deliveries.map((delivery) =>
                element(
                  "span",
                  { title: delivery.last_error || `${delivery.attempts} attempt(s)` },
                  badge(`${delivery.channel}: ${delivery.state}`, deliveryTone[delivery.state]),
                ),
              ),
            )
          : element("div", { class: "meta" }, "Listed here only (no delivery channel)."),
        messageArea,
        reminder.done_at ? null : element("div", { class: "actions" }, act("snooze", { in: "10m" }, "Snoozed for 10 minutes."), act("done", {}, "Marked done.")),
      ),
    );
  }
  list.append(...[pager(response.page, response.reminders.length)].filter(Boolean));
  return element(
    "div",
    null,
    viewHeader("Reminders", "Set your own, see what is coming, and what was sent.", element("a", { href: "#/account" }, "Reminder settings")),
    setReminderCard(),
    element("h3", null, "Coming up"),
    coming,
    element("h3", null, "Sent"),
    list,
  );
}

// ---------------------------------------------------------------------------
// Account and reminder settings

async function preferencesCard() {
  const view = await api("GET", "/v1/notifications/preferences");
  const preference = view.preference;
  const sourceText = {
    default: "Reminders are off: nothing is set up yet. Saving turns them on.",
    config: "These settings come from the server configuration until you save your own.",
    user: `Your own settings${view.updated_at ? `, saved ${formatTimestamp(view.updated_at)}` : ""}.`,
  }[view.source];
  const withCurrent = (choices, current) =>
    choices.includes(current) ? choices : [...choices, current].sort((left, right) => left - right);

  const enabled = checkbox("Send me reminders", view.source === "default" ? true : preference.enabled);
  const channelBoxes = view.available_channels.map((channel) => ({
    channel,
    ...checkbox(channel, preference.channels.includes(channel)),
  }));

  // Lead days: pick from fixed choices; the server allows at most eight.
  const leadChoices = preference.lead_days.reduce(withCurrent, [1, 2, 3, 5, 7, 14, 30, 60, 90]);
  const leadBoxes = leadChoices.map((days) => ({
    days,
    ...checkbox(days === 1 ? "1 day" : `${days} days`, preference.lead_days.includes(days)),
  }));
  const syncLeadLimit = () => {
    const chosen = leadBoxes.filter((box) => box.input.checked).length;
    for (const box of leadBoxes) {
      box.input.disabled = !box.input.checked && chosen >= MAX_LEAD_DAYS;
    }
  };
  for (const box of leadBoxes) {
    box.input.addEventListener("change", syncLeadLimit);
  }
  syncLeadLimit();

  const onDueDate = checkbox("On the due date", preference.remind_on_due_date);
  const overdueEvery = select(
    withCurrent([0, 1, 2, 3, 7, 14, 30], preference.overdue_repeat_days).map((days) => [
      String(days),
      days === 0 ? "Once" : days === 1 ? "Every day" : days === 7 ? "Every week" : `Every ${days} days`,
    ]),
    String(preference.overdue_repeat_days),
  );
  const overdueHorizon = select(
    withCurrent([7, 14, 30, 60, 90, 180, 365], preference.overdue_horizon_days).map((days) => [
      String(days),
      `For ${days} days`,
    ]),
    String(preference.overdue_horizon_days),
  );
  const deliverAt = element("input", { type: "time", value: preference.deliver_at, required: true, step: 60 });
  const zone = view.source === "default" ? browserTimeZone() : preference.timezone;
  let zoneNames = [];
  try {
    zoneNames = Intl.supportedValuesOf("timeZone");
  } catch {
    zoneNames = [];
  }
  if (!zoneNames.includes(zone)) {
    zoneNames = [zone, ...zoneNames];
  }
  if (!zoneNames.includes("UTC")) {
    zoneNames = ["UTC", ...zoneNames];
  }
  const timezone = select(
    zoneNames.map((name) => [name, name.replaceAll("_", " ")]),
    zone,
  );

  const messageArea = element("div");
  const save = element("button", { type: "submit", class: "primary" }, "Save");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(save, messageArea, async () => {
          await api("PUT", "/v1/notifications/preferences", {
            enabled: enabled.input.checked,
            channels: channelBoxes.filter((box) => box.input.checked).map((box) => box.channel),
            lead_days: leadBoxes.filter((box) => box.input.checked).map((box) => box.days),
            remind_on_due_date: onDueDate.input.checked,
            overdue_repeat_days: Number(overdueEvery.value),
            overdue_horizon_days: Number(overdueHorizon.value),
            deliver_at: deliverAt.value.slice(0, 5),
            timezone: timezone.value,
          });
          setFlash("success", "Reminder settings saved.");
          render();
        });
      },
    },
    element("h3", null, "Reminders"),
    element("p", { class: "hint" }, sourceText),
    enabled.label,
    element(
      "fieldset",
      null,
      element("legend", null, "Deliver through"),
      channelBoxes.length
        ? element("div", { class: "choices" }, channelBoxes.map((box) => box.label))
        : element("p", { class: "hint" }, "This server has no delivery channels; reminders are only listed."),
    ),
    element(
      "fieldset",
      null,
      element("legend", null, "Days before the due date"),
      element("div", { class: "choices" }, leadBoxes.map((box) => box.label)),
      element("p", { class: "hint" }, `Up to ${MAX_LEAD_DAYS}.`),
    ),
    onDueDate.label,
    element(
      "div",
      { class: "row" },
      labelled("Time of day", deliverAt),
      labelled("Time zone", timezone, `Your browser: ${browserTimeZone()}`),
    ),
    element(
      "div",
      { class: "row" },
      labelled("When overdue, remind", overdueEvery),
      labelled("Keep reminding", overdueHorizon),
    ),
    element("div", { class: "actions" }, save),
    messageArea,
  );
  return form;
}

async function accountView() {
  const parts = [viewHeader("Settings")];
  if (remindersAvailable()) {
    parts.push(await preferencesCard());
  } else {
    parts.push(notice("info", "Reminders are not configured on this server."));
  }
  return element("div", null, parts);
}

// ---------------------------------------------------------------------------
// Rendering

const VIEWS = {
  search: searchView,
  entry: entryView,
  inbox: inboxView,
  commitments: commitmentsView,
  remember: rememberView,
  assistant: assistantView,
  ingest: ingestView,
  reminders: remindersView,
  account: accountView,
};

async function render() {
  const generation = ++state.renderGeneration;
  const root = document.getElementById("app");
  if (!state.session) {
    root.replaceChildren(signInView());
    const focusTarget = root.querySelector("[autofocus]");
    if (focusTarget) {
      focusTarget.focus();
    }
    return;
  }
  const route = currentRoute();
  const allowed = new Set([...navigationItems().map(([name]) => name), "entry"]);
  if (!VIEWS[route.name] || !allowed.has(route.name)) {
    location.replace(defaultRoute());
    return;
  }
  const placeholder = spinnerNotice("Loading…");
  root.replaceChildren(...layout(route.name, placeholder));
  let content;
  try {
    content = await VIEWS[route.name](route);
  } catch (error) {
    content = errorNotice(error);
  }
  if (generation !== state.renderGeneration || !state.session) {
    return;
  }
  placeholder.replaceWith(content);
  const focusTarget = root.querySelector("main [autofocus]");
  if (focusTarget) {
    focusTarget.focus();
  }
}

async function start() {
  window.addEventListener("hashchange", () => render());
  const storedToken = readStoredToken();
  if (storedToken) {
    state.token = storedToken;
    try {
      state.session = await api("GET", "/v1/session");
    } catch (error) {
      state.token = null;
      if (error instanceof ApiError && error.status === 401) {
        forgetToken();
        setFlash("warning", "Your saved token is no longer accepted. Sign in again.");
      } else {
        setFlash("error", describeError(error));
      }
    }
  }
  render();
}

// After every deferred script (admin.js adds its views) has run.
document.addEventListener("DOMContentLoaded", start);
