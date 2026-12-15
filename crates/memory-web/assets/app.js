// Memory web UI: a single-page app over the memory-server REST API, reached
// through memory-web's `api/` pass-through. Entry bodies, titles and model
// output are untrusted, so all content is added as text nodes or through
// `element()`; nothing is assigned to `innerHTML`.
"use strict";

const TOKEN_KEY = "memory.token";
const ENTRY_TYPES = [
  "commitment",
  "decision",
  "person",
  "preference",
  "project",
  "event",
  "reference",
  "concept",
  "sensitive",
];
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
};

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

function entryHref(spaceId, path) {
  return `#/entry/${encodeURIComponent(spaceId)}/${entryPathSegments(path)}`;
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

/** Links to an entry; wikilink targets may omit `.md`. */
function linkTargetPath(target) {
  const trimmed = target.trim().replace(/^\.\//, "").replace(/^\/+/, "");
  return trimmed.endsWith(".md") ? trimmed : `${trimmed}.md`;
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

async function api(method, path, body) {
  const headers = { Accept: "application/json" };
  if (state.token) {
    headers.Authorization = `Bearer ${state.token}`;
  }
  const init = { method, headers, cache: "no-store", credentials: "omit" };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body);
  }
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
    if (error.status === 403) {
      return `Not allowed: ${error.message}`;
    }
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

const spacePath = (spaceId) => `/v1/spaces/${encodeURIComponent(spaceId)}`;

// ---------------------------------------------------------------------------
// Session

function spacesAllowing(operation) {
  if (!state.session) {
    return [];
  }
  return state.session.spaces
    .filter((space) => space.operations.includes(operation))
    .map((space) => space.space_id);
}

function mayInSpace(spaceId, operation) {
  return spacesAllowing(operation).includes(spaceId);
}

function mayManageReminders() {
  return Boolean(state.session && state.session.personal_operations.includes("manage_notifications"));
}

function signOut(message) {
  forgetToken();
  state.token = null;
  state.session = null;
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

function renderInline(text, spaceId) {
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
      nodes.push(
        target.trim() && spaceId
          ? element("a", { href: entryHref(spaceId, linkTargetPath(target)) }, (label || targetPart).trim())
          : token,
      );
    } else if (match[3]) {
      nodes.push(element("strong", null, renderInline(token.slice(2, -2), spaceId)));
    } else if (match[4] || match[5]) {
      nodes.push(element("em", null, renderInline(token.slice(1, -1), spaceId)));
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

function renderMarkdown(markdown, spaceId) {
  const container = element("div", { class: "body" });
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n");
  let paragraph = [];
  let list = null;
  let quote = [];

  const flushParagraph = () => {
    if (paragraph.length) {
      container.append(element("p", null, renderInline(paragraph.join(" "), spaceId)));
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
      container.append(element("blockquote", null, renderInline(quote.join(" "), spaceId)));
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
      container.append(element(`h${level}`, null, renderInline(heading[2], spaceId)));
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
          renderInline(content, spaceId),
        ),
      );
      continue;
    }
    if (list && /^\s{2,}\S/.test(line)) {
      list.lastElementChild.append(" ", ...renderInline(line.trim(), spaceId));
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

function entryLink(spaceId, path, text) {
  return element("a", { href: entryHref(spaceId, path) }, text || path);
}

function spaceOptions(spaceIds, includeAll) {
  const options = spaceIds.map((spaceId) => [spaceId, spaceId]);
  return includeAll ? [["", "All spaces"], ...options] : options;
}

function viewHeader(title, lede, ...extra) {
  return element(
    "div",
    null,
    element("div", { class: "view-header" }, element("h2", null, title), ...extra),
    lede ? element("p", { class: "lede" }, lede) : null,
  );
}

function splitList(text) {
  return text
    .split(/[\n,]/)
    .map((item) => item.trim())
    .filter(Boolean);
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
    placeholder: "Paste your access token",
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
    labelled("Access token", tokenInput, "A token from the memory server configuration. It is sent only to this server."),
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
      element("h1", null, element("img", { src: "icon.svg", alt: "" }), "Memory"),
      takeFlash(),
      form,
    ),
  );
}

// ---------------------------------------------------------------------------
// Layout

function navigationItems() {
  const items = [];
  if (spacesAllowing("search").length) {
    items.push(["search", "Search"]);
  }
  if (spacesAllowing("review_inbox").length) {
    items.push(["inbox", "Inbox"]);
  }
  if (spacesAllowing("list_commitments").length) {
    items.push(["commitments", "Commitments"]);
  }
  if (spacesAllowing("write_inbox").length) {
    items.push(["remember", "Remember"]);
    items.push(["ingest", "Ingest"]);
  }
  if (mayManageReminders() && state.session.reminders_available) {
    items.push(["reminders", "Reminders"]);
  }
  items.push(["account", mayManageReminders() ? "Settings" : "Account"]);
  if (state.session.admin && VIEWS.admin) {
    items.push(["admin", "Admin"]);
  }
  return items;
}

function defaultRoute() {
  const [first] = navigationItems();
  return `#/${first[0]}`;
}

function layout(routeName, content) {
  const session = state.session;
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
    element("a", { class: "brand", href: defaultRoute() }, element("img", { src: "icon.svg", alt: "" }), "Memory"),
    nav,
    element(
      "div",
      { class: "who" },
      element("span", null, session.principal.display_name),
      element("button", { type: "button", class: "small", onclick: () => signOut() }, "Sign out"),
    ),
  );
  return [header, element("main", null, takeFlash(), content)];
}

// ---------------------------------------------------------------------------
// Search

async function searchView(route) {
  const spaces = spacesAllowing("search");
  const query = route.query.get("q") || "";
  const space = route.query.get("space") || "";
  const entryType = route.query.get("type") || "";
  const queryInput = element("input", {
    type: "search",
    value: query,
    placeholder: "What do you want to recall?",
    "aria-label": "Search query",
    autofocus: !query,
  });
  const spaceSelect = select(spaceOptions(spaces, true), space, { "aria-label": "Space" });
  const typeSelect = select(
    [["", "Any type"], ...ENTRY_TYPES.map((type) => [type, type])],
    entryType,
    { "aria-label": "Entry type" },
  );
  const inbox = checkbox("Inbox", route.query.has("inbox"));
  const archived = checkbox("Archived", route.query.has("archived"));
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
            space: spaceSelect.value,
            type: typeSelect.value,
            inbox: inbox.input.checked,
            archived: archived.input.checked,
          }),
        );
      },
    },
    element("div", { class: "grow" }, queryInput),
    spaceSelect,
    typeSelect,
    inbox.label,
    archived.label,
    element("button", { type: "submit", class: "primary" }, "Search"),
  );
  const results = element("div");
  const view = element("div", null, viewHeader("Search", "Reviewed knowledge across your spaces."), form, results);
  if (!query) {
    results.append(emptyState("Search titles and text of your entries. Inbox and archived entries are left out unless you tick them."));
    return view;
  }
  results.append(spinnerNotice("Searching…"));
  try {
    const response = await api("POST", "/v1/search", {
      query,
      spaces: space ? [space] : [],
      entry_types: entryType ? [entryType] : [],
      include_inbox: route.query.has("inbox"),
      include_archived: route.query.has("archived"),
      limit: 50,
    });
    results.replaceChildren();
    if (!response.hits.length) {
      results.append(emptyState(`Nothing found for “${query}”.`));
    }
    for (const hit of response.hits) {
      results.append(
        element(
          "article",
          { class: "card" },
          element("h3", null, entryLink(hit.space_id, hit.path, hit.title || hit.path)),
          element(
            "div",
            { class: "meta" },
            badge(hit.entry_type, "accent"),
            hit.status !== "active" ? statusBadge(hit.status) : null,
            staleBadge(hit.stale_after),
            element("span", { class: "path" }, `${hit.space_id}:${hit.path}`),
          ),
          hit.snippet ? element("p", { class: "snippet" }, hit.snippet) : null,
        ),
      );
    }
  } catch (error) {
    results.replaceChildren(errorNotice(error));
  }
  return view;
}

// ---------------------------------------------------------------------------
// Entry

function completionButton(spaceId, path, completed, messageArea) {
  if (!mayInSpace(spaceId, "update_commitment")) {
    return null;
  }
  const button = element(
    "button",
    {
      type: "button",
      class: completed ? "" : "primary",
      onclick: () =>
        busy(button, messageArea, async () => {
          const response = await api("POST", `${spacePath(spaceId)}/commitments/complete`, {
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
  const [spaceId, ...pathSegments] = route.segments;
  const path = pathSegments.join("/");
  if (!spaceId || !path) {
    return notice("error", "This link does not name an entry.");
  }
  const entry = await api("GET", `${spacePath(spaceId)}/entries/${entryPathSegments(path)}`);
  const messageArea = element("div");
  const fields = element("dl", { class: "fields" });
  const addField = (name, value) => {
    if (value !== null && value !== undefined && value !== "" && !(Array.isArray(value) && !value.length)) {
      fields.append(element("dt", null, name), element("dd", null, value));
    }
  };
  addField("Space", spaceId);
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

  const isCommitment = entry.entry_type === "commitment";
  const completed = isCommitment ? entry.extra.completed : null;
  const linkList = (title, paths) =>
    element(
      "div",
      null,
      element("h4", null, title),
      paths.length
        ? element("ul", null, paths.map((target) => element("li", null, entryLink(spaceId, linkTargetPath(target), target))))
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
      ? element("div", { class: "actions" }, completionButton(spaceId, entry.path, completed, messageArea))
      : null,
    element("div", { class: "card" }, renderMarkdown(entry.body, spaceId)),
    fields,
    element("div", { class: "links" }, linkList("Links to", entry.outgoing_links), linkList("Linked from", entry.backlinks)),
  );
}

// ---------------------------------------------------------------------------
// Inbox

function inboxEditor(spaceId, item, reload) {
  const titleInput = element("input", { type: "text", value: item.title || "" });
  const typeInput = element("input", { type: "text", value: item.entry_type, list: "entry-types" });
  const destinationInput = element("input", { type: "text", value: item.target_path || "", class: "path" });
  const staleInput = element("input", { type: "date", value: item.stale_after || "" });
  const bodyInput = element("textarea", { class: "tall" });
  bodyInput.value = item.body;
  const messageArea = element("div");

  const changes = () => {
    const update = {};
    if (titleInput.value.trim() && titleInput.value.trim() !== (item.title || "")) {
      update.title = titleInput.value.trim();
    }
    if (typeInput.value.trim() && typeInput.value.trim() !== item.entry_type) {
      update.entry_type = typeInput.value.trim();
    }
    if (destinationInput.value.trim() && destinationInput.value.trim() !== (item.target_path || "")) {
      update.destination_path = destinationInput.value.trim();
    }
    if (staleInput.value && staleInput.value !== (item.stale_after || "")) {
      update.stale_after = staleInput.value;
    }
    if (bodyInput.value !== item.body) {
      update.body = bodyInput.value;
    }
    return update;
  };
  const submitWith = (decision, button) =>
    busy(button, messageArea, async () => {
      const response = await api("POST", `${spacePath(spaceId)}/inbox/review`, {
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
  const saveButton = element("button", { type: "button" }, "Save, keep in inbox");
  saveButton.addEventListener("click", () => submitWith("edit", saveButton));
  const acceptButton = element("button", { type: "button", class: "primary" }, "Accept with changes");
  acceptButton.addEventListener("click", () => submitWith("accept", acceptButton));

  return element(
    "div",
    { class: "editor stack" },
    element("div", { class: "row" }, labelled("Title", titleInput), labelled("Type", typeInput), labelled("Stale after", staleInput)),
    labelled("Destination path", destinationInput, "Where the entry goes when accepted."),
    labelled("Body", bodyInput),
    element("div", { class: "actions" }, acceptButton, saveButton),
    messageArea,
  );
}

function mergeEditor(spaceId, item, reload) {
  const intoInput = element("input", {
    type: "text",
    value: item.refines || "",
    class: "path",
    placeholder: "people/sam.md",
    required: true,
  });
  const bodyInput = element("textarea", { placeholder: "Leave empty to append this proposal's text to the entry." });
  const messageArea = element("div");
  const mergeButton = element("button", { type: "submit", class: "primary" }, "Merge");
  return element(
    "form",
    {
      class: "editor stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(mergeButton, messageArea, async () => {
          const response = await api("POST", `${spacePath(spaceId)}/inbox/review`, {
            inbox_path: item.path,
            decision: "merge",
            merge_into: intoInput.value.trim(),
            body: bodyInput.value.trim() ? bodyInput.value : null,
          });
          setFlash("success", `Merged into ${response.final_path}.`);
          reload();
        });
      },
    },
    labelled("Merge into", intoInput, "An existing entry in this space."),
    labelled("Merged body (optional)", bodyInput),
    element("div", { class: "actions" }, mergeButton),
    messageArea,
  );
}

function inboxCard(spaceId, item, reload) {
  const messageArea = element("div");
  const editorArea = element("div");
  const toggleEditor = (build) => {
    const open = editorArea.dataset.open === build.name;
    editorArea.replaceChildren();
    editorArea.dataset.open = open ? "" : build.name;
    if (!open) {
      editorArea.append(build(spaceId, item, reload));
    }
  };
  const decide = (decision, button) =>
    busy(button, messageArea, async () => {
      const response = await api("POST", `${spacePath(spaceId)}/inbox/review`, { inbox_path: item.path, decision });
      setFlash("success", decision === "accept" ? `Accepted as ${response.final_path}.` : "Rejected and archived.");
      reload();
    });

  const acceptButton = element("button", { type: "button", class: "primary small" }, "Accept");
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
      element("span", { class: "path" }, item.target_path ? `→ ${item.target_path}` : item.path),
    ),
    item.conflicts_with.length
      ? notice(
          "error",
          "Contradicts ",
          item.conflicts_with.map((path, index) => [index ? ", " : "", entryLink(spaceId, path)]),
          ". Accepting marks both as contested.",
        )
      : null,
    item.refines
      ? notice("warning", "Adds to ", entryLink(spaceId, item.refines), ". Consider merging instead of accepting.")
      : null,
    item.quotes.length
      ? element(
          "div",
          { class: "quotes" },
          item.quotes.map((quote) => element("blockquote", null, `“${quote}”`)),
        )
      : null,
    renderMarkdown(item.body, spaceId),
    item.sources.length
      ? element("div", { class: "meta" }, "Sources: ", item.sources.map((source) => element("span", { class: "path" }, source)))
      : null,
    element(
      "div",
      { class: "actions" },
      acceptButton,
      element("button", { type: "button", class: "small", onclick: () => toggleEditor(inboxEditor) }, "Edit…"),
      element("button", { type: "button", class: "small", onclick: () => toggleEditor(mergeEditor) }, "Merge…"),
      rejectButton,
    ),
    messageArea,
    editorArea,
  );
}

async function inboxView(route) {
  const spaces = spacesAllowing("review_inbox");
  const spaceId = spaces.includes(route.segments[0]) ? route.segments[0] : spaces[0];
  const spaceSelect = select(spaceOptions(spaces, false), spaceId, {
    "aria-label": "Space",
    onchange: (event) => navigate(`#/inbox/${encodeURIComponent(event.target.value)}`),
  });
  const list = element("div", null, spinnerNotice("Loading the inbox…"));
  const view = element(
    "div",
    null,
    viewHeader("Inbox", "Proposals wait here until you accept, edit, merge or reject them.", spaces.length > 1 ? spaceSelect : null),
    element("datalist", { id: "entry-types" }, ENTRY_TYPES.map((type) => element("option", { value: type }))),
    list,
  );
  const response = await api("GET", `${spacePath(spaceId)}/inbox`);
  list.replaceChildren();
  if (!response.items.length) {
    list.append(emptyState(`The ${spaceId} inbox is empty.`));
  }
  const reload = () => render();
  for (const item of response.items) {
    list.append(inboxCard(spaceId, item, reload));
  }
  return view;
}

// ---------------------------------------------------------------------------
// Commitments

async function commitmentsView(route) {
  const spaces = spacesAllowing("list_commitments");
  const space = route.query.get("space") || "";
  const spaceSelect = select(spaceOptions(spaces, true), space, { "aria-label": "Space" });
  const completed = checkbox("Done", route.query.has("completed"));
  const inbox = checkbox("Inbox", route.query.has("inbox"));
  const archived = checkbox("Archived", route.query.has("archived"));
  const applyFilters = () =>
    navigate(
      routeHref("commitments", {
        space: spaceSelect.value,
        completed: completed.input.checked,
        inbox: inbox.input.checked,
        archived: archived.input.checked,
      }),
    );
  for (const control of [spaceSelect, completed.input, inbox.input, archived.input]) {
    control.addEventListener("change", applyFilters);
  }
  const list = element("div", null, spinnerNotice("Loading commitments…"));
  const view = element(
    "div",
    null,
    viewHeader("Commitments", "Open commitments, soonest due first."),
    element("div", { class: "filters" }, spaces.length > 1 ? spaceSelect : null, element("span", { class: "hint" }, "Also show:"), completed.label, inbox.label, archived.label),
    list,
  );

  const parameters = new URLSearchParams();
  if (space) {
    parameters.set("spaces", space);
  }
  for (const [flag, name] of [
    ["completed", "include_completed"],
    ["inbox", "include_inbox"],
    ["archived", "include_archived"],
  ]) {
    if (route.query.has(flag)) {
      parameters.set(name, "true");
    }
  }
  parameters.set("limit", "500");
  const response = await api("GET", `/v1/commitments?${parameters}`);
  list.replaceChildren();
  if (!response.commitments.length) {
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
          element("h3", null, entryLink(commitment.space_id, commitment.path, commitment.title || commitment.path)),
          element(
            "div",
            { class: "meta" },
            spaces.length > 1 ? badge(commitment.space_id) : null,
            commitment.status !== "active" ? statusBadge(commitment.status) : null,
            commitment.assignee ? element("span", null, `for ${commitment.assignee}`) : null,
            done ? badge(`done ${commitment.completed}`, "success") : null,
          ),
          messageArea,
        ),
        live ? completionButton(commitment.space_id, commitment.path, commitment.completed, messageArea) : element("span"),
      ),
    );
  }
  return view;
}

// ---------------------------------------------------------------------------
// Remember

function proposalResult(spaceId, response) {
  if (response.outcome === "duplicate") {
    return notice(
      "warning",
      "Not added: ",
      response.duplicate_of ? entryLink(spaceId, response.duplicate_of) : "an existing entry",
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
      mayInSpace(spaceId, "review_inbox") ? element("a", { href: `#/inbox/${encodeURIComponent(spaceId)}` }, "Open the inbox") : null,
    ),
    response.conflicts_with.length
      ? notice("error", "It contradicts ", response.conflicts_with.map((path, index) => [index ? ", " : "", entryLink(spaceId, path)]), ".")
      : null,
    response.refines ? notice("warning", "It adds to ", entryLink(spaceId, response.refines), "; you may want to merge it.") : null,
    response.warnings.map((warning) => notice("warning", warning)),
  );
}

function rememberView() {
  const spaces = spacesAllowing("write_inbox");
  const spaceSelect = select(spaceOptions(spaces, false), spaces[0]);
  const typeSelect = select(
    [...ENTRY_TYPES.filter((type) => type !== "sensitive").map((type) => [type, type]), ["", "other…"]],
    "commitment",
  );
  const customType = element("input", { type: "text", placeholder: "Custom type", hidden: true });
  const titleInput = element("input", { type: "text", required: true, maxlength: 300 });
  const bodyInput = element("textarea", { required: true });
  const dueInput = element("input", { type: "date" });
  const dueLabel = labelled("Due", dueInput);
  const staleInput = element("input", { type: "date" });
  const attributionSelect = select(
    [["", "Default for my account"], ...Object.entries(ATTRIBUTIONS)],
    "",
  );
  const sourcesInput = element("input", { type: "text", placeholder: "https://…, meeting 2026-12-01" });
  const targetInput = element("input", { type: "text", class: "path", placeholder: "Chosen from the type and title" });
  const syncType = () => {
    customType.hidden = typeSelect.value !== "";
    dueLabel.hidden = typeSelect.value !== "commitment";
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
          const entryType = typeSelect.value || customType.value.trim();
          if (!entryType) {
            throw new Error("Choose a type.");
          }
          const spaceId = spaceSelect.value;
          const response = await api("POST", `${spacePath(spaceId)}/inbox`, {
            entry_type: entryType,
            title: titleInput.value.trim(),
            body: bodyInput.value,
            attribution: attributionSelect.value || null,
            sources: splitList(sourcesInput.value),
            target_path: targetInput.value.trim() || null,
            stale_after: staleInput.value || null,
            due: entryType === "commitment" && dueInput.value ? dueInput.value : null,
          });
          result.replaceChildren(proposalResult(spaceId, response));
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
      spaces.length > 1 ? labelled("Space", spaceSelect) : null,
      labelled("Type", element("div", { class: "stack" }, typeSelect, customType)),
      dueLabel,
    ),
    labelled("Title", titleInput),
    labelled("Text", bodyInput, "Markdown. Link other entries with [[path/to/entry]]."),
    element(
      "details",
      null,
      element("summary", null, "More options"),
      element(
        "div",
        { class: "stack" },
        element("div", { class: "row" }, labelled("Attribution", attributionSelect), labelled("Stale after", staleInput)),
        labelled("Sources", sourcesInput, "Comma-separated."),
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
// Ingest

function ingestReport(spaceId, report) {
  const parts = [];
  if (report.already_ingested) {
    parts.push(notice("info", "This exact source was ingested before; nothing new was extracted. Tick “Extract again” to force it."));
  }
  if (report.proposed.length) {
    parts.push(
      notice(
        "success",
        `${report.proposed.length} proposal${report.proposed.length === 1 ? "" : "s"} added to the inbox. `,
        mayInSpace(spaceId, "review_inbox") ? element("a", { href: `#/inbox/${encodeURIComponent(spaceId)}` }, "Review them") : null,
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
          element("li", null, duplicate.title, " — ", entryLink(spaceId, duplicate.existing_path)),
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

function ingestView() {
  const spaces = spacesAllowing("write_inbox");
  const spaceSelect = select(spaceOptions(spaces, false), spaces[0]);
  const formatSelect = select(
    [
      ["text", "Plain text"],
      ["markdown", "Markdown"],
      ["chat-json", "Chat transcript (JSON)"],
    ],
    "text",
  );
  const fileInput = element("input", { type: "file", accept: ".txt,.md,.markdown,.json,text/*,application/json" });
  const contentInput = element("textarea", { class: "tall", required: true, placeholder: "Paste notes, an email, a chat log…" });
  const kindInput = element("input", { type: "text", value: "web" });
  const referenceInput = element("input", { type: "text", placeholder: `pasted ${localToday()}` });
  const ownersInput = element("input", { type: "text", placeholder: "Names you go by in this source" });
  const force = checkbox("Extract again even if this exact text was ingested before", false);
  fileInput.addEventListener("change", async () => {
    const [file] = fileInput.files;
    if (!file) {
      return;
    }
    contentInput.value = await file.text();
    if (!referenceInput.value) {
      referenceInput.value = file.name;
    }
    if (/\.json$/i.test(file.name)) {
      formatSelect.value = "chat-json";
    } else if (/\.(md|markdown)$/i.test(file.name)) {
      formatSelect.value = "markdown";
    }
  });

  const result = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Extract");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, result, async () => {
          const spaceId = spaceSelect.value;
          result.replaceChildren(spinnerNotice("Extracting… this waits for the model and can take a minute."));
          const response = await api("POST", `${spacePath(spaceId)}/ingest`, {
            source_kind: kindInput.value.trim() || "web",
            source_reference: referenceInput.value.trim() || `pasted ${localToday()}`,
            format: formatSelect.value,
            content: contentInput.value,
            owner_names: splitList(ownersInput.value),
            force: force.input.checked,
          });
          result.replaceChildren(ingestReport(spaceId, response));
        });
      },
    },
    element("div", { class: "row" }, spaces.length > 1 ? labelled("Space", spaceSelect) : null, labelled("Format", formatSelect), labelled("File", fileInput)),
    labelled("Source text", contentInput, "Secrets such as API keys are refused before anything is stored."),
    element(
      "details",
      null,
      element("summary", null, "Provenance"),
      element(
        "div",
        { class: "stack" },
        element("div", { class: "row" }, labelled("Source kind", kindInput), labelled("Reference", referenceInput)),
        labelled("Your names", ownersInput, "Comma-separated; used to tell your statements from others'."),
        force.label,
      ),
    ),
    element("div", { class: "actions" }, submit),
  );
  return element(
    "div",
    null,
    viewHeader("Ingest", "Archive a source and let the model propose entries from it. Each proposal quotes the source."),
    form,
    result,
  );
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
    default:
      return reminder.kind;
  }
}

async function remindersView() {
  const response = await api("GET", "/v1/reminders?limit=200");
  const list = element("div");
  if (!response.reminders.length) {
    list.append(
      emptyState("No reminders yet. They appear here once a commitment you can read comes due under your reminder settings."),
    );
  }
  const deliveryTone = { delivered: "success", pending: "", failed: "warning", abandoned: "danger" };
  for (const reminder of response.reminders) {
    list.append(
      element(
        "article",
        { class: "card" },
        element("h3", null, entryLink(reminder.space_id, reminder.entry_path, reminder.title)),
        element(
          "div",
          { class: "meta" },
          badge(reminderKindText(reminder), reminder.kind === "overdue" ? "danger" : reminder.kind === "due_today" ? "warning" : "accent"),
          element("span", null, `due ${reminder.due}`),
          element("span", null, `sent ${formatTimestamp(reminder.created_at)}`),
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
      ),
    );
  }
  return element(
    "div",
    null,
    viewHeader("Reminders", "Reminders sent to you, newest first.", element("a", { href: "#/account" }, "Reminder settings")),
    list,
  );
}

// ---------------------------------------------------------------------------
// Account and reminder settings

function sessionCard() {
  const session = state.session;
  return element(
    "section",
    { class: "card" },
    element("h3", null, "Signed in"),
    element(
      "dl",
      { class: "fields" },
      element("dt", null, "Name"),
      element("dd", null, `${session.principal.display_name} (${session.principal.principal_id}, ${session.principal.kind})`),
      element("dt", null, "Token"),
      element("dd", { class: "path" }, session.token_id),
      session.spaces.map((space) => [
        element("dt", null, `${space.space_id}`),
        element("dd", null, badge(space.role, "accent"), " ", space.operations.join(", ")),
      ]),
    ),
  );
}

async function preferencesCard() {
  const view = await api("GET", "/v1/notifications/preferences");
  const preference = view.preference;
  const sourceText = {
    default: "Reminders are off: nothing is set up for you yet. Saving turns them on.",
    config: "These settings come from the server configuration until you save your own.",
    user: `Your own settings${view.updated_at ? `, saved ${formatTimestamp(view.updated_at)}` : ""}.`,
  }[view.source];

  const enabled = checkbox("Send me reminders", view.source === "default" ? true : preference.enabled);
  const channelBoxes = view.available_channels.map((channel) => ({
    channel,
    ...checkbox(channel, preference.channels.includes(channel)),
  }));
  const leadDays = element("input", { type: "text", value: preference.lead_days.join(", "), inputmode: "numeric" });
  const onDueDate = checkbox("On the due date", preference.remind_on_due_date);
  const overdueEvery = element("input", { type: "number", min: 0, max: 365, value: String(preference.overdue_repeat_days) });
  const overdueHorizon = element("input", { type: "number", min: 0, max: 3650, value: String(preference.overdue_horizon_days) });
  const deliverAt = element("input", { type: "time", value: preference.deliver_at, required: true });
  const zone = view.source === "default" ? browserTimeZone() : preference.timezone;
  const timezone = element("input", { type: "text", value: zone, list: "time-zones", required: true });
  let zoneNames = [];
  try {
    zoneNames = Intl.supportedValuesOf("timeZone");
  } catch {
    zoneNames = [];
  }
  const readableSpaces = spacesAllowing("list_commitments");
  const spaceBoxes = readableSpaces.map((spaceId) => ({
    spaceId,
    ...checkbox(spaceId, preference.spaces.includes(spaceId)),
  }));

  const messageArea = element("div");
  const save = element("button", { type: "submit", class: "primary" }, "Save");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(save, messageArea, async () => {
          const lead = splitList(leadDays.value).map(Number);
          if (lead.some((days) => !Number.isInteger(days) || days < 1)) {
            throw new Error("Days before must be whole numbers of 1 or more, such as “7, 1”.");
          }
          await api("PUT", "/v1/notifications/preferences", {
            enabled: enabled.input.checked,
            channels: channelBoxes.filter((box) => box.input.checked).map((box) => box.channel),
            lead_days: lead,
            remind_on_due_date: onDueDate.input.checked,
            overdue_repeat_days: Number(overdueEvery.value),
            overdue_horizon_days: Number(overdueHorizon.value),
            deliver_at: deliverAt.value.slice(0, 5),
            timezone: timezone.value.trim(),
            spaces: spaceBoxes.filter((box) => box.input.checked).map((box) => box.spaceId),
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
      "div",
      { class: "row" },
      labelled("Days before", leadDays, "Comma-separated, such as 7, 1."),
      labelled("Time of day", deliverAt),
      labelled("Time zone", timezone, `Your browser: ${browserTimeZone()}`),
    ),
    element("datalist", { id: "time-zones" }, zoneNames.map((name) => element("option", { value: name }))),
    onDueDate.label,
    element(
      "div",
      { class: "row" },
      labelled("Overdue: repeat every (days)", overdueEvery, "0 reminds once."),
      labelled("Overdue: stop after (days)", overdueHorizon),
    ),
    readableSpaces.length > 1
      ? element(
          "fieldset",
          null,
          element("legend", null, "Only these spaces"),
          element("p", { class: "hint" }, "Leave all unticked for every space you can read."),
          element("div", { class: "choices" }, spaceBoxes.map((box) => box.label)),
        )
      : null,
    element("div", { class: "actions" }, save),
    messageArea,
  );
  return form;
}

async function accountView() {
  const parts = [viewHeader(mayManageReminders() ? "Settings" : "Account"), sessionCard()];
  if (mayManageReminders()) {
    if (state.session.reminders_available) {
      parts.push(await preferencesCard());
    } else {
      parts.push(notice("info", "Reminders are not configured on this server."));
    }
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
