// View 3: Knowledge — Instant Search + Type Pills + List|Graph Toggle +
// + New Modal + Clean Two-Column Entity Dossier / Note Detail View.

import {
  ATTRIBUTIONS,
  PAGE_SIZE,
  api,
  attributionBadge,
  badge,
  busy,
  cacheEntityTitle,
  cachedEntityTitle,
  checkbox,
  confirmDialog,
  el,
  emptyState,
  entityPicker,
  entryHref,
  entryLink,
  entryTypeSelect,
  entryTypes,
  errorNotice,
  formatTimestamp,
  labelled,
  listEditor,
  navigate,
  notice,
  openAttachment,
  openModal,
  pageControls,
  renderMarkdown,
  resolveEntityTitles,
  routeHref,
  select,
  setChildren,
  spinnerNotice,
  staleBadge,
  state,
  statusBadge,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";
import { graphBrowserPanel, graphCanvas, neighbourhood } from "./graph.js";

function formatFieldVal(val) {
  if (val === null || val === undefined) return "";
  if (typeof val === "string" || typeof val === "number" || typeof val === "boolean") return String(val);
  if (Array.isArray(val) && val.every((x) => typeof x !== "object")) return val.join(", ");
  return JSON.stringify(val);
}

function keyValueEditor(initialFields = {}) {
  const rows = el("div", { class: "stack-sm" });
  const addRow = (key = "", val = "") => {
    const keyInput = el("input", { type: "text", class: "path", value: key, placeholder: "field_name" });
    const valInput = el("input", { type: "text", value: val, placeholder: "value" });
    const rmBtn = el("button", { type: "button", class: "small icon-btn", "aria-label": "Remove field" }, svgIcon("close", 13));
    const row = el("div", { class: "row-inline" }, el("div", { class: "grow" }, keyInput), el("div", { class: "grow-15" }, valInput), rmBtn);
    rmBtn.addEventListener("click", () => row.remove());
    rows.append(row);
  };
  for (const [k, v] of Object.entries(initialFields || {})) {
    addRow(k, typeof v === "string" ? v : JSON.stringify(v));
  }
  const addBtn = el("button", { type: "button", class: "small" }, svgIcon("plus", 13), "Add field");
  addBtn.addEventListener("click", () => addRow("", ""));

  return {
    element: el("div", { class: "stack-sm" }, rows, el("div", null, addBtn)),
    readObject: () => {
      const obj = {};
      for (const row of rows.children) {
        const inputs = row.querySelectorAll("input");
        const k = inputs[0].value.trim();
        const raw = inputs[1].value.trim();
        if (!k) continue;
        if (!raw) {
          obj[k] = "";
          continue;
        }
        try {
          obj[k] = JSON.parse(raw);
        } catch {
          obj[k] = raw;
        }
      }
      return obj;
    },
  };
}

// ---------------------------------------------------------------------------
// + New Entry / Entity Modal

function openNewEntryModal() {
  const types = entryTypes();
  const typeSel = entryTypeSelect(types[0] ? types[0].name : "person");
  const titleInput = el("input", { type: "text", required: true, maxlength: 300, placeholder: "e.g. Aram Grigoryan or Architecture Decision" });
  const slugInput = el("input", { type: "text", class: "path", maxlength: 200, placeholder: "Optional, e.g. people/aram-grigoryan" });
  const sensitiveBox = checkbox("Sensitive (restricts to allow_sensitive providers)", false);
  const aliasesEditor = listEditor([], "Alias or nickname", "Add alias");
  const aliasesWrap = labelled("Aliases", aliasesEditor.element);
  const trackedHint = el("div", { class: "hint" });
  const fieldsEditor = keyValueEditor({});
  const bodyInput = el("textarea", { placeholder: "Markdown notes. Link entities with [[ent_<ulid>|Label]]." });

  const syncType = () => {
    const def = types.find((t) => t.name === typeSel.value);
    const isEntity = Boolean(def && def.identifiable);
    aliasesWrap.hidden = !isEntity;
    if (def && def.tracked_fields && def.tracked_fields.length) {
      trackedHint.textContent = `Tracked fields for ${def.name}: ${def.tracked_fields.map((f) => f.name).join(", ")}`;
      trackedHint.hidden = false;
    } else {
      trackedHint.hidden = true;
    }
  };
  typeSel.addEventListener("change", syncType);
  syncType();

  const msg = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, "Create");
  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, msg, async () => {
          const payload = {
            entry_type: typeSel.value,
            title: titleInput.value.trim(),
            body: bodyInput.value,
            sensitive: sensitiveBox.input.checked,
          };
          if (slugInput.value.trim()) payload.slug = slugInput.value.trim();
          const fields = fieldsEditor.readObject();
          if (Object.keys(fields).length) payload.fields = fields;
          if (!aliasesWrap.hidden) {
            const aliases = aliasesEditor.values();
            if (aliases.length) payload.aliases = aliases;
          }
          const created = await api("POST", "/v1/entries", payload);
          modal.close();
          toast("success", `Created ${created.title}.`);
          navigate(entryHref(created.entry_id));
        });
      },
    },
    el("div", { class: "row" }, labelled("Type", typeSel), labelled("Title", titleInput)),
    labelled("Slug (optional)", slugInput),
    sensitiveBox.label,
    aliasesWrap,
    trackedHint,
    labelled("Custom fields", fieldsEditor.element),
    labelled("Body (Markdown)", bodyInput),
    msg,
    el("div", { class: "actions end" }, submit),
  );
  const modal = openModal({ title: "New Entry / Entity", body: form, wide: true });
}

// ---------------------------------------------------------------------------
// Knowledge Browser (#/knowledge)

export async function knowledgeView(route) {
  const rawView = route.query.get("view");
  let viewMode = rawView === "graph" ? "graph" : rawView === "duplicates" ? "duplicates" : "list";
  let queryText = route.query.get("q") || "";
  let selectedType = route.query.get("type") || "";
  let entitiesOnly = route.query.has("entity_only");
  let includeArchived = route.query.has("archived");
  let offset = Number(route.query.get("offset")) || 0;

  const searchInput = el("input", {
    type: "search",
    value: queryText,
    placeholder: "Search titles, aliases, fields, and notes…",
    "aria-label": "Search knowledge",
  });
  const archivedBox = checkbox("Show archived", includeArchived);

  const listHost = el("div", { class: "stack-sm" });
  let graphPanel = null;

  const loadList = async () => {
    setChildren(listHost, spinnerNotice("Searching…"));
    try {
      const response = await api("POST", "/v1/search", {
        query: queryText,
        entry_types: selectedType ? [selectedType] : [],
        is_entity: entitiesOnly ? true : null,
        include_archived: includeArchived,
        limit: PAGE_SIZE,
        offset,
      });
      const hits = response.hits || [];
      for (const h of hits) cacheEntityTitle(h.entry_id, h.title);

      if (!hits.length) {
        setChildren(
          listHost,
          emptyState(queryText ? `Nothing found for “${queryText}”` : "No entries yet", "Create an entity or capture a thought from Today."),
        );
        return;
      }

      setChildren(
        listHost,
        hits.map((hit) =>
          el(
            "article",
            {
              class: "card stack-sm clickable",
              onclick: () => navigate(entryHref(hit.entry_id)),
            },
            el(
              "div",
              { class: "row-inline between" },
              el("strong", null, el("a", { href: entryHref(hit.entry_id) }, hit.title || hit.entry_id)),
              el(
                "div",
                { class: "row-inline" },
                badge(hit.entry_type, "accent"),
                hit.is_entity ? badge("entity") : null,
                hit.status !== "active" ? statusBadge(hit.status) : null,
                staleBadge(hit.stale_after),
              ),
            ),
            hit.snippet ? el("p", { class: "hint m-0" }, hit.snippet) : null,
            hit.slug ? el("div", { class: "path hint" }, hit.slug) : null,
          ),
        ),
        pageControls(
          response.page.offset,
          hits.length,
          response.page.offset > 0,
          response.page.next_offset !== null && response.page.next_offset !== undefined,
          () => {
            offset = Math.max(0, response.page.offset - response.page.limit);
            loadList();
          },
          () => {
            offset = response.page.next_offset;
            loadList();
          },
        ),
      );
    } catch (error) {
      setChildren(listHost, errorNotice(error));
    }
  };

  const loadGraph = async () => {
    setChildren(listHost, spinnerNotice("Loading knowledge graph…"));
    try {
      graphPanel = await graphBrowserPanel({
        searchText: queryText,
        includeArchived,
        focusId: route.query.get("focus") || "",
      });
      setChildren(listHost, graphPanel.element);
    } catch (error) {
      setChildren(listHost, errorNotice(error));
    }
  };

  const loadDuplicates = async () => {
    setChildren(listHost, spinnerNotice("Scanning entities for duplicates…"));
    try {
      const allEntities = [];
      let pageOffset = 0;
      while (allEntities.length < 1000) {
        const response = await api("POST", "/v1/search", {
          query: "",
          is_entity: true,
          include_archived: false,
          limit: 200,
          offset: pageOffset,
        });
        const hits = response.hits || [];
        for (const h of hits) {
          cacheEntityTitle(h.entry_id, h.title);
          allEntities.push(h);
        }
        if (response.page.next_offset === null || response.page.next_offset === undefined || !hits.length) {
          break;
        }
        pageOffset = response.page.next_offset;
      }

      const byTitle = new Map();
      for (const item of allEntities) {
        const key = (item.title || "").trim().toLowerCase().replace(/\s+/g, " ");
        if (!key) continue;
        if (!byTitle.has(key)) byTitle.set(key, []);
        byTitle.get(key).push(item);
      }

      const groups = [];
      for (const items of byTitle.values()) {
        if (items.length < 2) continue;
        const typeCounts = new Map();
        for (const item of items) {
          typeCounts.set(item.entry_type, (typeCounts.get(item.entry_type) || 0) + 1);
        }
        const hasSameTypeDup = [...typeCounts.values()].some((count) => count >= 2);
        groups.push({
          title: items[0].title || items[0].entry_id,
          items,
          hasSameTypeDup,
        });
      }

      groups.sort((a, b) => {
        if (a.hasSameTypeDup !== b.hasSameTypeDup) return a.hasSameTypeDup ? -1 : 1;
        return a.title.localeCompare(b.title);
      });

      if (!groups.length) {
        setChildren(
          listHost,
          emptyState("No duplicate entities found", "All active entities have distinct titles."),
        );
        return;
      }

      setChildren(
        listHost,
        groups.map((group) =>
          el(
            "article",
            { class: "card stack-sm" },
            el(
              "div",
              { class: "row-inline between" },
              el("strong", null, group.title),
              el(
                "div",
                { class: "row-inline" },
                badge(`${group.items.length} entities`),
                badge(
                  group.hasSameTypeDup ? "same type" : "different types",
                  group.hasSameTypeDup ? "warning" : "accent",
                ),
              ),
            ),
            el(
              "div",
              { class: "stack-sm" },
              group.items.map((item) => {
                const mergeBtn = el(
                  "button",
                  {
                    type: "button",
                    class: "small",
                    onclick: async () => {
                      const others = group.items.filter((other) => other.entry_id !== item.entry_id);
                      const ok = await confirmDialog({
                        title: `Keep “${item.title}” (${item.entry_type})`,
                        message: `Merge ${others.length} other “${group.title}” entit${others.length === 1 ? "y" : "ies"} (${others.map((o) => `${o.entry_type} …${o.entry_id.slice(-6)}`).join(", ")}) into ${item.entry_type} …${item.entry_id.slice(-6)}? Aliases, links, and table references will be rewritten atomically.`,
                        confirmLabel: "Keep & merge others",
                        tone: "primary",
                      });
                      if (!ok) return;
                      await busy(mergeBtn, null, async () => {
                        for (const other of others) {
                          await api("POST", "/v1/entities/merge", {
                            source_id: other.entry_id,
                            target_id: item.entry_id,
                          });
                        }
                        toast(
                          "success",
                          `Merged ${others.length} duplicate${others.length === 1 ? "" : "s"} into ${item.title} (${item.entry_type}).`,
                        );
                        await loadDuplicates();
                      });
                    },
                  },
                  "Keep & merge others",
                );
                return el(
                  "div",
                  { class: "row-inline between" },
                  el(
                    "div",
                    { class: "stack-sm grow" },
                    el(
                      "div",
                      { class: "row-inline" },
                      el("a", { href: entryHref(item.entry_id) }, item.title || item.entry_id),
                      badge(item.entry_type, "accent"),
                      el("span", { class: "path hint" }, `…${item.entry_id.slice(-6)}`),
                    ),
                    item.snippet ? el("div", { class: "hint" }, item.snippet) : null,
                  ),
                  mergeBtn,
                );
              }),
            ),
          ),
        ),
      );
    } catch (error) {
      setChildren(listHost, errorNotice(error));
    }
  };

  const refresh = () => {
    if (viewMode === "graph") loadGraph();
    else if (viewMode === "duplicates") loadDuplicates();
    else loadList();
  };

  let debounce = null;
  searchInput.addEventListener("input", () => {
    queryText = searchInput.value;
    offset = 0;
    if (viewMode === "graph" && graphPanel) {
      graphPanel.updateSearch(queryText);
      return;
    }
    clearTimeout(debounce);
    debounce = setTimeout(loadList, 180);
  });

  archivedBox.input.addEventListener("change", () => {
    includeArchived = archivedBox.input.checked;
    offset = 0;
    refresh();
  });

  const typePills = [];
  const updatePills = () => {
    for (const p of typePills) {
      const pressed =
        (p.kind === "all" && !selectedType && !entitiesOnly) ||
        (p.kind === "entities" && entitiesOnly && !selectedType) ||
        (p.kind === "type" && selectedType === p.value);
      p.btn.setAttribute("aria-pressed", String(pressed));
    }
  };

  const makePill = (label, kind, value = "") => {
    const btn = el(
      "button",
      {
        type: "button",
        class: "pill",
        onclick: () => {
          if (kind === "all") {
            selectedType = "";
            entitiesOnly = false;
          } else if (kind === "entities") {
            selectedType = "";
            entitiesOnly = true;
          } else {
            selectedType = value;
            entitiesOnly = false;
          }
          offset = 0;
          updatePills();
          if (viewMode === "list") loadList();
        },
      },
      label,
    );
    typePills.push({ btn, kind, value });
    return btn;
  };

  const pillsBar = el(
    "div",
    { class: "pill-bar" },
    makePill("All", "all"),
    makePill("Entities Only", "entities"),
    ...entryTypes().map((t) => makePill(t.name, "type", t.name)),
  );
  updatePills();

  const toggleBtns = [
    ["list", "List", "list"],
    ["graph", "Graph", "graph"],
    ["duplicates", "Duplicates", "duplicates"],
  ].map(([mode, label, icon]) =>
    el(
      "button",
      {
        type: "button",
        "aria-pressed": String(viewMode === mode),
        onclick: () => {
          navigate(
            routeHref("knowledge", {
              view: mode === "list" ? "" : mode,
              q: queryText.trim(),
              type: selectedType,
              entity_only: entitiesOnly,
              archived: includeArchived,
            }),
          );
        },
      },
      svgIcon(icon, 14),
      label,
    ),
  );

  const newBtn = el(
    "button",
    { type: "button", class: "primary small", onclick: openNewEntryModal },
    svgIcon("plus", 14),
    "New",
  );

  refresh();

  return el(
    "div",
    { class: "stack" },
    viewHeader(
      "Knowledge",
      "Browse and search entities, notes, and the connections between them.",
      el("div", { class: "segmented" }, toggleBtns),
      newBtn,
    ),
    viewMode !== "duplicates"
      ? el(
          "div",
          { class: "row-inline" },
          el("div", { class: "grow-min-220" }, searchInput),
          archivedBox.label,
        )
      : null,
    viewMode === "list" ? pillsBar : null,
    listHost,
  );
}

// ---------------------------------------------------------------------------
// Entity Dossier / Entry Detail (#/entry/<id>)

const STATUS_TRANSITIONS = {
  active: ["contested", "stale", "archived"],
  contested: ["active", "archived"],
  stale: ["active", "archived"],
  archived: ["active"],
};

function openEditEntryModal(entry) {
  const titleInput = el("input", { type: "text", value: entry.title || "", required: true, maxlength: 300 });
  const slugInput = el("input", { type: "text", class: "path", value: entry.slug || "", maxlength: 200 });
  const typeSelect = entryTypeSelect(entry.entry_type);
  const statusChoices = [entry.status, ...(STATUS_TRANSITIONS[entry.status] || [])];
  const statusSelect = select(statusChoices.map((s) => [s, s]), entry.status);
  const sensitiveBox = checkbox("Sensitive", Boolean(entry.sensitive));
  const attributionSelect = select(Object.entries(ATTRIBUTIONS), entry.attribution || "stated-by-owner");
  const authorInput = el("input", { type: "text", value: entry.author || "", maxlength: 300 });
  const staleInput = el("input", { type: "date", value: entry.stale_after || "" });
  const aliases = listEditor(entry.aliases || [], "Alias", "Add alias");
  const sources = listEditor(entry.sources || [], "Source URL or note", "Add source");
  const fieldsEditor = keyValueEditor(entry.fields || {});
  const bodyInput = el("textarea", { class: "tall" });
  bodyInput.value = entry.body || "";

  const msg = el("div");
  const saveBtn = el("button", { type: "submit", class: "primary" }, "Save Changes");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(saveBtn, msg, async () => {
          const patch = {};
          const title = titleInput.value.trim();
          if (title && title !== (entry.title || "")) patch.title = title;
          const slug = slugInput.value.trim();
          if (slug !== (entry.slug || "")) patch.slug = slug || null;
          if (bodyInput.value.trimEnd() !== (entry.body || "").trimEnd()) patch.body = bodyInput.value;
          if (typeSelect.value !== entry.entry_type) patch.entry_type = typeSelect.value;
          if (statusSelect.value !== entry.status) patch.status = statusSelect.value;
          if (sensitiveBox.input.checked !== Boolean(entry.sensitive)) patch.sensitive = sensitiveBox.input.checked;
          if (attributionSelect.value !== entry.attribution) patch.attribution = attributionSelect.value;
          const author = authorInput.value.trim();
          if (author !== (entry.author || "")) patch.author = author || null;
          if (staleInput.value !== (entry.stale_after || "")) patch.stale_after = staleInput.value || null;

          const newAliases = aliases.values();
          if (newAliases.join("\n") !== (entry.aliases || []).join("\n")) patch.aliases = newAliases;
          const newSources = sources.values();
          if (newSources.join("\n") !== (entry.sources || []).join("\n")) patch.sources = newSources;

          const nextFields = fieldsEditor.readObject();
          const fieldPatch = {};
          const oldFields = entry.fields || {};
          for (const k of new Set([...Object.keys(oldFields), ...Object.keys(nextFields)])) {
            if (!(k in nextFields)) {
              fieldPatch[k] = null;
            } else if (JSON.stringify(oldFields[k]) !== JSON.stringify(nextFields[k])) {
              fieldPatch[k] = nextFields[k];
            }
          }
          if (Object.keys(fieldPatch).length) patch.fields = fieldPatch;

          if (!Object.keys(patch).length) {
            modal.close();
            return;
          }
          await api("PATCH", `/v1/entries/${encodeURIComponent(entry.entry_id)}`, patch);
          modal.close();
          toast("success", "Entry updated.");
          state.render();
        });
      },
    },
    el("div", { class: "row" }, labelled("Title", titleInput), labelled("Slug", slugInput)),
    el("div", { class: "row" }, labelled("Type", typeSelect), labelled("Status", statusSelect), labelled("Attribution", attributionSelect)),
    el("div", { class: "row" }, labelled("Author", authorInput), labelled("Stale after", staleInput), el("div", { class: "self-end" }, sensitiveBox.label)),
    labelled("Body (Markdown)", bodyInput),
    labelled("Custom fields", fieldsEditor.element),
    entry.is_entity ? labelled("Aliases", aliases.element) : null,
    labelled("Sources", sources.element),
    msg,
    el("div", { class: "actions end" }, saveBtn),
  );

  const modal = openModal({ title: `Edit ${entry.title}`, body: form, wide: true });
}

function openMergeModal(entry) {
  const targetPicker = entityPicker("", {
    required: true,
    excludeIds: [entry.entry_id],
    placeholder: "Search target entity to merge into…",
  });
  const msg = el("div");
  const mergeBtn = el("button", { type: "submit", class: "primary" }, "Merge Into Target");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(mergeBtn, msg, async () => {
          const targetId = targetPicker.input.value.trim();
          if (targetId === entry.entry_id) {
            throw new Error("Pick a different entity than the one being merged.");
          }
          const res = await api("POST", "/v1/entities/merge", {
            source_id: entry.entry_id,
            target_id: targetId,
          });
          modal.close();
          toast("success", `Merged into ${res.target.title} (${res.table_rows_rewritten} rows updated).`);
          navigate(entryHref(res.target_id));
        });
      },
    },
    notice("warning", `Merges “${entry.title}” into the selected target entity. All aliases, wikilinks, and table references are rewritten atomically.`),
    labelled("Target entity", targetPicker.element),
    msg,
    el("div", { class: "actions end" }, mergeBtn),
  );

  const modal = openModal({ title: "Merge Entity", body: form });
}

function renderDossierSlice(slice, entityId) {
  const cols = (slice.table.columns || []).filter((c) => !c.deprecated);
  const formatCell = (col, val) => {
    if (val === null || val === undefined) return el("span", { class: "hint" }, "—");
    const kind = col.column_type && col.column_type.kind;
    if (kind === "money" && typeof val === "object") return `${val.amount} ${val.currency || ""}`.trim();
    if (kind === "entity_ref" && typeof val === "string") return entryLink(val, cachedEntityTitle(val) || val);
    if (kind === "multi_entity_ref" && Array.isArray(val)) {
      return val.map((id, i) => [i ? ", " : "", entryLink(id, cachedEntityTitle(id) || id)]);
    }
    if (kind === "attachment" && typeof val === "string") {
      return el("button", { type: "button", class: "link", onclick: () => openAttachment(val) }, "View attachment");
    }
    if (kind === "bool") return val ? "✓" : "—";
    if (typeof val === "object") return JSON.stringify(val);
    return String(val);
  };

  return el(
    "div",
    { class: "card stack-sm" },
    el(
      "div",
      { class: "row-inline between" },
      el("strong", null, slice.table.title),
      el(
        "div",
        { class: "actions" },
        el(
          "a",
          {
            class: "button small",
            href: `#/tables/${encodeURIComponent(slice.table.slug)}?prefill_entity=${encodeURIComponent(entityId)}`,
          },
          "+ Add Row",
        ),
        el("a", { class: "button small", href: `#/tables/${encodeURIComponent(slice.table.slug)}` }, "Open table"),
      ),
    ),
    el(
      "div",
      { class: "table-wrap" },
      el(
        "table",
        { class: "data-table" },
        el("thead", null, el("tr", null, cols.map((c) => el("th", null, c.name)))),
        el(
          "tbody",
          null,
          slice.rows.map((r) =>
            el(
              "tr",
              { onclick: () => navigate(`#/tables/${encodeURIComponent(slice.table.slug)}?highlight=${encodeURIComponent(r.row_id)}`) },
              cols.map((c) => el("td", null, formatCell(c, r.cells[c.name]))),
            ),
          ),
        ),
      ),
    ),
  );
}

export async function entryDetailView(route) {
  const entryId = route.segments[0] || "";
  if (!entryId) {
    return notice("error", "Missing entry ID.");
  }

  const entry = await api("GET", `/v1/entries/${encodeURIComponent(entryId)}`);
  cacheEntityTitle(entry.entry_id, entry.title);

  let dossier = null;
  let contextBriefing = null;
  if (entry.is_entity) {
    [dossier, contextBriefing] = await Promise.all([
      api("GET", `/v1/entities/${encodeURIComponent(entryId)}/dossier`),
      api("GET", `/v1/briefing?scope=context&entity_id=${encodeURIComponent(entryId)}`).catch(() => null),
    ]);
    // Resolve entity refs inside table slices
    const refIds = [];
    for (const slice of dossier.table_slices || []) {
      for (const row of slice.rows || []) {
        for (const val of Object.values(row.cells || {})) {
          if (typeof val === "string" && val.startsWith("ent_")) refIds.push(val);
          if (Array.isArray(val)) for (const x of val) if (typeof x === "string" && x.startsWith("ent_")) refIds.push(x);
        }
      }
    }
    await resolveEntityTitles(refIds);
  }

  // Overflow menu
  const menuPopover = el("div", { class: "menu-popover", hidden: true });
  if (entry.status === "archived") {
    menuPopover.append(
      el(
        "button",
        {
          type: "button",
          onclick: async () => {
            menuPopover.hidden = true;
            await api("PATCH", `/v1/entries/${encodeURIComponent(entry.entry_id)}`, { status: "active" });
            toast("success", "Entry restored.");
            state.render();
          },
        },
        "Restore to active",
      ),
    );
  } else {
    menuPopover.append(
      el(
        "button",
        {
          type: "button",
          onclick: async () => {
            menuPopover.hidden = true;
            if (await confirmDialog({ title: "Archive entry?", message: `Archive “${entry.title}”?` })) {
              await api("DELETE", `/v1/entries/${encodeURIComponent(entry.entry_id)}`);
              toast("success", "Entry archived.");
              state.render();
            }
          },
        },
        "Archive",
      ),
    );
  }
  menuPopover.append(
    el(
      "button",
      {
        type: "button",
        class: "text-danger",
        onclick: async () => {
          menuPopover.hidden = true;
          if (
            await confirmDialog({
              title: "Hard forget permanently?",
              message: `Permanently delete “${entry.title}” from memory.turso? This cannot be undone.`,
              confirmLabel: "Hard Forget",
            })
          ) {
            await api("DELETE", `/v1/entries/${encodeURIComponent(entry.entry_id)}?hard=true`);
            toast("success", "Entry permanently deleted.");
            navigate("#/knowledge");
          }
        },
      },
      "Hard Forget",
    ),
  );
  const menuBtn = el(
    "button",
    {
      type: "button",
      class: "small icon-btn",
      "aria-label": "More actions",
      onclick: (e) => {
        e.stopPropagation();
        menuPopover.hidden = !menuPopover.hidden;
      },
    },
    svgIcon("more", 15),
  );
  document.addEventListener("click", () => {
    menuPopover.hidden = true;
  });

  // Left main column
  const bodyCard = el(
    "div",
    { class: "card" },
    entry.body ? renderMarkdown(entry.body, entry.outgoing_links) : el("p", { class: "hint m-0" }, "No notes yet."),
  );

  const slicesNodes =
    dossier && dossier.table_slices && dossier.table_slices.length
      ? [
          el("div", { class: "section-head" }, el("h3", null, "Related Tables")),
          ...dossier.table_slices.map((s) => renderDossierSlice(s, entry.entry_id)),
        ]
      : [];

  // Context triggers + quick add
  const contextTriggers = (contextBriefing && contextBriefing.context_triggers) || [];
  const quickCtxInput = el("input", { type: "text", placeholder: "Add a context reminder for next time you view this entity…" });
  const quickCtxBtn = el("button", { type: "submit", class: "small primary" }, "Add");
  const contextSection = entry.is_entity
    ? el(
        "div",
        { class: "card stack-sm" },
        el("h4", null, `Context Reminders (${contextTriggers.length})`),
        contextTriggers.length
          ? el(
              "ul",
              { class: "op-list" },
              contextTriggers.map((t) =>
                el(
                  "li",
                  { class: "op-item between" },
                  el("span", null, t.title),
                  el(
                    "button",
                    {
                      type: "button",
                      class: "small",
                      onclick: async () => {
                        await api("POST", `/v1/triggers/${encodeURIComponent(t.trigger_id)}/done`, {});
                        toast("success", "Context reminder done.");
                        state.render();
                      },
                    },
                    "Done",
                  ),
                ),
              ),
            )
          : el("p", { class: "hint m-0" }, "No active context reminders."),
        el(
          "form",
          {
            class: "row-inline",
            onsubmit: (e) => {
              e.preventDefault();
              if (!quickCtxInput.value.trim()) return;
              busy(quickCtxBtn, null, async () => {
                await api("POST", "/v1/triggers", {
                  title: quickCtxInput.value.trim(),
                  condition: { kind: "context", context_kind: "person", entity_id: entry.entry_id },
                  delivery_mode: "pull_only",
                  context_entity_id: entry.entry_id,
                });
                toast("success", "Context reminder added.");
                state.render();
              });
            },
          },
          el("div", { class: "grow" }, quickCtxInput),
          quickCtxBtn,
        ),
      )
    : null;

  // Right sidebar: Profile fields, Aliases, Field History, Connections, Provenance
  const fieldPairs = Object.entries(entry.fields || {});
  const profileCard =
    fieldPairs.length || (entry.aliases && entry.aliases.length)
      ? el(
          "div",
          { class: "card stack-sm" },
          el("h4", null, entry.is_entity ? "Profile" : "Fields"),
          fieldPairs.length
            ? el(
                "dl",
                { class: "fields" },
                fieldPairs.flatMap(([k, v]) => [el("dt", null, k.replaceAll("_", " ")), el("dd", null, formatFieldVal(v))]),
              )
            : null,
          entry.aliases && entry.aliases.length
            ? el("div", { class: "stack-sm" }, el("span", { class: "hint" }, "Aliases"), el("div", { class: "pill-bar" }, entry.aliases.map((a) => badge(a))))
            : null,
        )
      : null;

  const historyRecords = (dossier && dossier.field_history) || [];
  const historyCard = historyRecords.length
    ? el(
        "div",
        { class: "card stack-sm" },
        el("h4", null, "Field History"),
        el(
          "div",
          { class: "timeline" },
          historyRecords.slice(0, 12).map((h) =>
            el(
              "div",
              { class: "timeline-item" },
              el("strong", null, h.field_name),
              " → ",
              el("code", null, formatFieldVal(h.value)),
              el("div", { class: "hint" }, `${h.valid_from || "?"} → ${h.valid_to || "present"}`),
            ),
          ),
        ),
      )
    : null;

  const localGraphHost = el("div");
  const showLocalGraphBtn = el(
    "button",
    {
      type: "button",
      class: "small",
      onclick: async () => {
        showLocalGraphBtn.disabled = true;
        try {
          const g = await api("GET", "/v1/graph");
          const near = neighbourhood(entry.entry_id, g.edges, 1);
          const nodes = g.nodes.filter((n) => near.has(n.id));
          const kept = new Set(nodes.map((n) => n.id));
          const edges = g.edges.filter((e) => kept.has(e.source) && kept.has(e.target));
          const drawn = graphCanvas({ nodes, edges }, { typeOrder: entryTypes().map((t) => t.name), focusId: entry.entry_id, compact: true });
          setChildren(
            localGraphHost,
            el("div", { class: "graph-panel" }, drawn.frame, el("div", { class: "graph-toolbar" }, el("span", { class: "hint" }, `${nodes.length} nodes`), drawn.controls)),
          );
          showLocalGraphBtn.hidden = true;
        } catch (err) {
          setChildren(localGraphHost, errorNotice(err));
          showLocalGraphBtn.disabled = false;
        }
      },
    },
    svgIcon("graph", 13),
    "Show Local Graph",
  );

  const connectionsCard = el(
    "div",
    { class: "card stack-sm" },
    el("h4", null, "Connections"),
    entry.outgoing_links.length
      ? el(
          "div",
          null,
          el("span", { class: "hint" }, "Outgoing"),
          el(
            "ul",
            { class: "compact-list" },
            entry.outgoing_links.map((l) => el("li", null, l.resolved_id ? entryLink(l.resolved_id, l.target_title || l.resolved_id) : l.target)),
          ),
        )
      : null,
    entry.backlinks.length
      ? el(
          "div",
          null,
          el("span", { class: "hint" }, "Backlinks"),
          el(
            "ul",
            { class: "compact-list" },
            entry.backlinks.map((b) => el("li", null, entryLink(b.source_id, b.source_title), " ", badge(b.source_type))),
          ),
        )
      : null,
    !entry.outgoing_links.length && !entry.backlinks.length ? el("p", { class: "hint m-0" }, "No links yet.") : null,
    el("div", { class: "actions" }, showLocalGraphBtn, el("a", { class: "button small", href: routeHref("knowledge", { view: "graph", focus: entry.entry_id }) }, "Full Graph")),
    localGraphHost,
  );

  const provenanceCard = el(
    "div",
    { class: "card stack-sm" },
    el("h4", null, "Provenance"),
    el(
      "dl",
      { class: "fields" },
      el("dt", null, "ID"),
      el("dd", { class: "path" }, entry.entry_id),
      entry.slug ? [el("dt", null, "Slug"), el("dd", { class: "path" }, entry.slug)] : null,
      el("dt", null, "Updated"),
      el("dd", null, formatTimestamp(entry.updated_at)),
      entry.author ? [el("dt", null, "Author"), el("dd", null, entry.author)] : null,
      entry.stale_after ? [el("dt", null, "Stale after"), el("dd", null, entry.stale_after)] : null,
      entry.merged_into ? [el("dt", null, "Merged into"), el("dd", null, entryLink(entry.merged_into))] : null,
    ),
    entry.sources && entry.sources.length
      ? el("div", null, el("span", { class: "hint" }, "Sources"), el("ul", { class: "compact-list" }, entry.sources.map((s) => el("li", { class: "path" }, s))))
      : null,
  );

  return el(
    "div",
    { class: "stack" },
    el("div", null, el("a", { href: "#/knowledge", class: "hint" }, "← Back to Knowledge")),
    viewHeader(
      entry.title || entry.entry_id,
      null,
      el("button", { type: "button", class: "small", onclick: () => openEditEntryModal(entry) }, "Edit"),
      entry.is_entity ? el("button", { type: "button", class: "small", onclick: () => openMergeModal(entry) }, "Merge…") : null,
      el("div", { class: "menu-wrap" }, menuBtn, menuPopover),
    ),
    el(
      "div",
      { class: "meta mt-neg-sm" },
      badge(entry.entry_type, "accent"),
      entry.is_entity ? badge("entity") : null,
      entry.sensitive ? badge("sensitive", "sensitive", "lock") : null,
      statusBadge(entry.status),
      attributionBadge(entry.attribution),
      staleBadge(entry.stale_after),
    ),
    el(
      "div",
      { class: "dossier-grid" },
      el("div", { class: "dossier-main stack" }, bodyCard, ...slicesNodes, contextSection),
      el("div", { class: "dossier-side stack" }, profileCard, historyCard, connectionsCard, provenanceCard),
    ),
  );
}
