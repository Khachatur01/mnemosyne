// Mnemosyne v2 Web UI entry point: boot, sign-in, 5-item shell, hash router,
// live Today pending badge, and global Cmd/Ctrl+K quick search palette.

import {
  ApiError,
  api,
  applyTheme,
  badge,
  busy,
  cacheEntityTitle,
  checkbox,
  closeAllModals,
  currentRoute,
  currentThemePref,
  cycleTheme,
  el,
  entryHref,
  errorNotice,
  labelled,
  navigate,
  openModal,
  readStoredToken,
  setChildren,
  signOut,
  spinnerNotice,
  state,
  storeToken,
  svgIcon,
  takeFlash,
} from "./core.js";
import { todayView } from "./views/today.js";
import { askView } from "./views/ask.js";
import { entryDetailView, knowledgeView } from "./views/knowledge.js";
import { tablesView } from "./views/tables.js";
import { settingsView } from "./views/settings.js";

const NAV_ITEMS = [
  ["today", "Today", "today"],
  ["ask", "Ask", "ask"],
  ["knowledge", "Knowledge", "knowledge"],
  ["tables", "Tables", "tables"],
  ["settings", "Settings", "settings"],
];

const VIEWS = {
  today: { render: todayView, wide: false, nav: "today", title: "Today" },
  ask: { render: askView, wide: false, nav: "ask", title: "Ask" },
  knowledge: { render: knowledgeView, wide: false, nav: "knowledge", title: "Knowledge" },
  entry: { render: entryDetailView, wide: true, nav: "knowledge", title: "Knowledge" },
  tables: { render: tablesView, wide: true, nav: "tables", title: "Tables" },
  settings: { render: settingsView, wide: false, nav: "settings", title: "Settings" },
};

// Redirect legacy bookmarks cleanly to the 5-view routes.
const LEGACY_REDIRECTS = {
  search: (route) => `#/knowledge${route.query.toString() ? `?${route.query}` : ""}`,
  graph: () => "#/knowledge?view=graph",
  changesets: () => "#/today",
  briefing: () => "#/today",
  remember: () => "#/today",
  inbox: () => "#/today",
  assistant: () => "#/ask?mode=chat",
  ingest: () => "#/settings/export",
  reminders: () => "#/today",
  account: () => "#/settings/notifications",
  admin: (route) => {
    const seg = route.segments[0];
    const map = { models: "models", types: "types", reminders: "notifications", general: "general", history: "general" };
    return `#/settings/${map[seg] || "models"}`;
  },
};

function themeLabel(pref) {
  return pref === "light" ? "Light" : pref === "dark" ? "Dark" : "Auto";
}

function themeIcon(pref) {
  return pref === "dark" ? "moon" : "sun";
}

function signInView() {
  const tokenInput = el("input", {
    type: "password",
    name: "token",
    autocomplete: "off",
    spellcheck: "false",
    required: true,
    autofocus: true,
    placeholder: "Paste owner token from admin.token",
  });
  const keep = checkbox("Keep me signed in on this device", false);
  const messageArea = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, "Sign in");
  const form = el(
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
          refreshPendingCount();
          navigate(location.hash && location.hash !== "#/" ? location.hash : "#/today");
        });
      },
    },
    labelled("Owner token", tokenInput, "Found via `cat /var/lib/mnemosyne/admin.token` (or your state dir)."),
    keep.label,
    el("div", { class: "actions" }, submit),
    messageArea,
  );

  return el(
    "main",
    { class: "signin" },
    el(
      "div",
      { class: "signin-brand" },
      el("img", { src: "icon.svg", alt: "" }),
      el("div", null, el("h2", null, "Mnemosyne"), el("div", { class: "hint" }, "Personal World Model")),
    ),
    takeFlash(),
    form,
  );
}

function openQuickSearchModal() {
  const input = el("input", {
    type: "search",
    placeholder: "Jump to an entry, entity, or table…",
    autofocus: true,
  });
  const results = el("div", { class: "stack-sm" });
  let timer = null;
  let tablesCache = null;

  const searchNow = async () => {
    const q = input.value.trim();
    try {
      const [searchRes, tablesRes] = await Promise.all([
        api("POST", "/v1/search", { query: q, limit: 8 }),
        tablesCache ? Promise.resolve(tablesCache) : api("GET", "/v1/tables"),
      ]);
      tablesCache = tablesRes;
      const nodes = [];
      const matchingTables = (tablesRes.tables || []).filter(
        (t) => !q || t.title.toLowerCase().includes(q.toLowerCase()) || t.slug.toLowerCase().includes(q.toLowerCase()),
      );
      if (matchingTables.length) {
        nodes.push(el("div", { class: "hint" }, "Tables"));
        for (const t of matchingTables.slice(0, 4)) {
          nodes.push(
            el(
              "a",
              {
                class: "op-item",
                href: `#/tables/${encodeURIComponent(t.slug)}`,
                onclick: () => closeAllModals(),
              },
              svgIcon("tables", 14),
              el("strong", null, t.title),
              el("span", { class: "path hint" }, t.slug),
            ),
          );
        }
      }
      if (searchRes.hits && searchRes.hits.length) {
        nodes.push(el("div", { class: "hint" }, "Knowledge & Entities"));
        for (const hit of searchRes.hits) {
          cacheEntityTitle(hit.entry_id, hit.title);
          nodes.push(
            el(
              "a",
              {
                class: "op-item",
                href: entryHref(hit.entry_id),
                onclick: () => closeAllModals(),
              },
              svgIcon("knowledge", 14),
              el("strong", null, hit.title || hit.entry_id),
              badge(hit.entry_type, "accent"),
              hit.is_entity ? badge("entity") : null,
            ),
          );
        }
      }
      setChildren(results, nodes.length ? nodes : el("p", { class: "hint" }, "No matching entries or tables."));
    } catch (error) {
      setChildren(results, errorNotice(error));
    }
  };

  input.addEventListener("input", () => {
    clearTimeout(timer);
    timer = setTimeout(searchNow, 150);
  });
  searchNow();

  openModal({
    title: "Quick Jump",
    body: el("div", { class: "stack" }, input, results),
  });
  input.focus();
}

function updateBadgeDom() {
  for (const node of document.querySelectorAll("[data-today-badge]")) {
    if (state.pendingCount > 0) {
      node.textContent = String(state.pendingCount);
      node.hidden = false;
    } else {
      node.hidden = true;
    }
  }
}

export async function refreshPendingCount() {
  if (!state.session) {
    state.pendingCount = 0;
    return;
  }
  try {
    const [clarify, review, briefing] = await Promise.all([
      api("GET", "/v1/changesets?status=needs_clarification&limit=50"),
      api("GET", "/v1/changesets?status=pending_review&limit=50"),
      api("GET", "/v1/briefing?scope=today"),
    ]);
    state.pendingCount =
      (clarify.changesets ? clarify.changesets.length : 0) +
      (review.changesets ? review.changesets.length : 0) +
      (briefing.due_triggers ? briefing.due_triggers.length : 0);
    updateBadgeDom();
  } catch {
    // Non-fatal background count refresh.
  }
}

state.refreshBadge = refreshPendingCount;

function buildShell(viewMeta, content) {
  const pref = currentThemePref();
  const themeBtn = el(
    "button",
    {
      type: "button",
      title: "Switch theme (Auto / Light / Dark)",
      onclick: () => {
        const next = cycleTheme();
        setChildren(themeBtn, svgIcon(themeIcon(next), 14), themeLabel(next));
      },
    },
    svgIcon(themeIcon(pref), 14),
    themeLabel(pref),
  );

  const railLinks = NAV_ITEMS.map(([name, label, icon]) =>
    el(
      "a",
      {
        class: "rail-link",
        href: `#/${name}`,
        "aria-current": viewMeta.nav === name ? "page" : null,
      },
      el("span", { class: "rail-link-inner" }, svgIcon(icon, 16), label),
      name === "today"
        ? el("span", { class: "nav-count", "data-today-badge": "1", hidden: state.pendingCount <= 0 }, String(state.pendingCount))
        : null,
    ),
  );

  const rail = el(
    "aside",
    { class: "rail" },
    el("a", { class: "rail-brand", href: "#/today" }, el("img", { src: "icon.svg", alt: "" }), "Mnemosyne"),
    el(
      "button",
      { type: "button", class: "cmd-trigger", onclick: openQuickSearchModal },
      el("span", { class: "cmd-trigger-left" }, svgIcon("search", 14), "Quick jump…"),
      el("span", { class: "kbd" }, "⌘K"),
    ),
    el("nav", { class: "rail-nav", "aria-label": "Main navigation" }, railLinks),
    el(
      "div",
      { class: "rail-footer" },
      el(
        "div",
        { class: "status-pill" },
        el("span", { class: state.serverOnline ? "status-dot" : "status-dot offline" }),
        state.serverOnline ? "Connected" : "Offline",
      ),
      el(
        "div",
        { class: "rail-actions" },
        themeBtn,
        el("button", { type: "button", onclick: () => signOut() }, "Sign out"),
      ),
    ),
  );

  const mobileBar = el(
    "header",
    { class: "mobile-bar" },
    el("a", { class: "rail-brand pad-0", href: "#/today" }, el("img", { src: "icon.svg", alt: "" }), viewMeta.title),
    el(
      "div",
      { class: "actions" },
      el("button", { type: "button", class: "small icon-btn", "aria-label": "Quick jump", onclick: openQuickSearchModal }, svgIcon("search", 15)),
      el(
        "button",
        {
          type: "button",
          class: "small icon-btn",
          "aria-label": "Switch theme",
          onclick: () => {
            cycleTheme();
            render();
          },
        },
        svgIcon(themeIcon(pref), 15),
      ),
      el("button", { type: "button", class: "small", onclick: () => signOut() }, "Sign out"),
    ),
  );

  const mobileNav = el(
    "nav",
    { class: "mobile-nav", "aria-label": "Mobile navigation" },
    NAV_ITEMS.map(([name, label, icon]) =>
      el(
        "a",
        { href: `#/${name}`, "aria-current": viewMeta.nav === name ? "page" : null },
        svgIcon(icon, 18),
        el("span", null, label),
        name === "today"
          ? el("span", { class: "nav-count", "data-today-badge": "1", hidden: state.pendingCount <= 0 }, String(state.pendingCount))
          : null,
      ),
    ),
  );

  const mainInner = el("div", { class: viewMeta.wide ? "main-inner wide" : "main-inner" }, takeFlash(), content);
  return [
    mobileBar,
    el("div", { class: "shell" }, rail, el("main", { class: "main-wrap" }, mainInner)),
    mobileNav,
  ];
}

export async function render() {
  const generation = ++state.renderGeneration;
  const root = document.getElementById("app");
  if (!state.session) {
    setChildren(root, signInView());
    const target = root.querySelector("[autofocus]");
    if (target) target.focus();
    return;
  }

  const route = currentRoute();
  if (LEGACY_REDIRECTS[route.name]) {
    location.replace(LEGACY_REDIRECTS[route.name](route));
    return;
  }
  const viewMeta = VIEWS[route.name];
  if (!viewMeta) {
    location.replace("#/today");
    return;
  }

  const isWide =
    viewMeta.wide ||
    (route.name === "knowledge" && route.query.get("view") === "graph");
  const effectiveMeta = { ...viewMeta, wide: isWide };

  const loading = spinnerNotice("Loading…");
  setChildren(root, buildShell(effectiveMeta, loading));

  let content;
  try {
    content = await viewMeta.render(route);
  } catch (error) {
    content = errorNotice(error);
  }
  if (generation !== state.renderGeneration) {
    return;
  }
  setChildren(root, buildShell(effectiveMeta, content));
}

state.render = render;

async function boot() {
  applyTheme(currentThemePref());
  const stored = readStoredToken();
  if (stored) {
    state.token = stored;
    try {
      state.session = await api("GET", "/v1/session");
      refreshPendingCount();
    } catch (error) {
      state.token = null;
      if (!(error instanceof ApiError && error.status === 401)) {
        state.flash = { tone: "error", message: describeSafeError(error) };
      }
    }
  }
  window.addEventListener("hashchange", () => {
    closeAllModals();
    render();
  });
  window.addEventListener("keydown", (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
      if (state.session) {
        event.preventDefault();
        openQuickSearchModal();
      }
    }
  });
  render();
}

function describeSafeError(error) {
  return error && error.message ? error.message : String(error);
}

boot();
