// View 4: Tables — Table Sidebar (row counts, sensitive lock, auto badge),
// Visual + New Table Column Builder (all 12 ColumnTypes, zero raw JSON),
// Clean Spreadsheet Grid (entity chips, money, attachments, totals footer, CSV),
// Add/Edit/Archive Row Modal, and Schema Editor Modal.

import {
  MAX_FILE_BYTES,
  api,
  apiUpload,
  badge,
  busy,
  cachedEntityTitle,
  checkbox,
  confirmDialog,
  downloadBlob,
  el,
  emptyState,
  entityPicker,
  entryHref,
  errorNotice,
  escapeCsvField,
  formatFileSize,
  formatMoney,
  isValidColumnName,
  isValidTableSlug,
  labelled,
  navigate,
  notice,
  openAttachment,
  openModal,
  resolveEntityTitles,
  routeHref,
  select,
  setChildren,
  slugify,
  spinnerNotice,
  state,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";

const COLUMN_TYPES = [
  ["text", "Text"],
  ["integer", "Integer"],
  ["decimal", "Decimal"],
  ["money", "Money"],
  ["bool", "Boolean (Checkbox)"],
  ["date", "Date"],
  ["date_time", "Date & Time"],
  ["enum", "Enum (Dropdown)"],
  ["entity_ref", "Entity Reference"],
  ["multi_entity_ref", "Multi-Entity Reference"],
  ["row_ref", "Row Reference"],
  ["attachment", "Attachment (File)"],
];

const ORDERABLE_KINDS = new Set(["text", "integer", "decimal", "money", "date", "date_time"]);

function colKind(col) {
  return col.column_type && col.column_type.kind ? col.column_type.kind : "text";
}

function formatMoneyValue(col, val) {
  const cur = (col.column_type && col.column_type.default_currency) || "";
  return formatMoney(val, cur);
}

function buildCsv(schema, rows) {
  const headers = ["_row_id", "_status", "_created_at", "_updated_at", "_source"];
  for (const col of schema.columns) {
    headers.push(col.name);
    if (colKind(col) === "money") {
      headers.push(`${col.name}_currency`);
    }
  }
  const lines = [headers.map(escapeCsvField).join(",")];
  for (const row of rows) {
    const vals = [row._row_id, row._status, row._created_at, row._updated_at, row._source || ""];
    for (const col of schema.columns) {
      const val = row[col.name];
      if (colKind(col) === "money") {
        if (val && typeof val === "object") {
          vals.push(val.amount ?? "", val.currency ?? "");
        } else {
          vals.push("", "");
        }
      } else if (Array.isArray(val)) {
        vals.push(val.join("; "));
      } else {
        vals.push(val ?? "");
      }
    }
    lines.push(vals.map(escapeCsvField).join(","));
  }
  return `${lines.join("\r\n")}\r\n`;
}

function toLocalDateTimeInput(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const pad2 = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}T${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

// ---------------------------------------------------------------------------
// Visual Column Row Builder (shared by + New Table and Schema Add Column)

function createColumnBuilderRow(allTables, entryTypeList, initial = null, onRemove = null) {
  const nameInput = el("input", {
    type: "text",
    class: "path",
    required: true,
    value: initial ? initial.name : "",
    placeholder: "e.g. amount, paid_on, payee",
  });
  const kindSel = select(COLUMN_TYPES, initial ? initial.column_type.kind : "text");
  const requiredBox = checkbox("Required", initial ? Boolean(initial.required) : false);
  const descInput = el("input", { type: "text", value: initial && initial.description ? initial.description : "", placeholder: "Optional help text" });

  // Type-specific option inputs
  const scaleInput = el("input", { type: "number", min: 0, max: 18, value: initial && initial.column_type.scale !== undefined ? String(initial.column_type.scale) : "2" });
  const scaleWrap = labelled("Scale (decimals)", scaleInput);

  const curInput = el("input", {
    type: "text",
    maxlength: 3,
    value: initial && initial.column_type.default_currency ? initial.column_type.default_currency : "USD",
    placeholder: "USD",
  });
  const curWrap = labelled("Default currency (3-letter)", curInput);

  const enumInput = el("input", {
    type: "text",
    value: initial && Array.isArray(initial.column_type.values) ? initial.column_type.values.join(", ") : "",
    placeholder: "planned, paid, reimbursed",
  });
  const enumWrap = labelled("Allowed values (comma-separated)", enumInput);

  const targetTypeBoxes = entryTypeList.map((t) => ({
    name: t.name,
    ...checkbox(t.name, initial && Array.isArray(initial.column_type.target_types) ? initial.column_type.target_types.includes(t.name) : false),
  }));
  const targetTypesWrap = el(
    "div",
    { class: "stack-sm" },
    el("span", { class: "label-sm" }, "Target entity types (optional)"),
    el("div", { class: "pill-bar" }, targetTypeBoxes.map((b) => b.label)),
  );

  const targetTableSel = select(
    allTables.length ? allTables.map((t) => [t.slug, `${t.title} (${t.slug})`]) : [["", "(no tables yet)"]],
    initial && initial.column_type.target_table ? initial.column_type.target_table : allTables[0] ? allTables[0].slug : "",
  );
  const targetTableWrap = labelled("Target table", targetTableSel);

  const syncKind = () => {
    const k = kindSel.value;
    scaleWrap.hidden = k !== "decimal";
    curWrap.hidden = k !== "money";
    enumWrap.hidden = k !== "enum";
    enumInput.required = k === "enum";
    targetTypesWrap.hidden = k !== "entity_ref" && k !== "multi_entity_ref";
    targetTableWrap.hidden = k !== "row_ref";
  };
  kindSel.addEventListener("change", syncKind);
  syncKind();

  const rmBtn = onRemove
    ? el("button", { type: "button", class: "small danger icon-btn", "aria-label": "Remove column", onclick: onRemove }, svgIcon("close", 13))
    : null;

  const node = el(
    "div",
    { class: "card-subtle stack-sm" },
    el(
      "div",
      { class: "row-inline between items-end" },
      el("div", { class: "grow-min-140" }, labelled("Column name", nameInput)),
      el("div", { class: "grow-min-160" }, labelled("Type", kindSel)),
      el("div", { class: "pb-sm" }, requiredBox.label),
      rmBtn,
    ),
    scaleWrap,
    curWrap,
    enumWrap,
    targetTypesWrap,
    targetTableWrap,
    labelled("Description (optional)", descInput),
  );

  const read = () => {
    const name = nameInput.value.trim();
    if (!isValidColumnName(name)) {
      throw new Error(`Invalid column name “${name}”: use lowercase letters, digits, and “_”, starting with a–z, and avoid SQLite reserved keywords.`);
    }
    const k = kindSel.value;
    let column_type;
    if (k === "decimal") {
      column_type = { kind: "decimal", scale: Math.max(0, Math.min(18, Number.parseInt(scaleInput.value, 10) || 2)) };
    } else if (k === "money") {
      const cur = curInput.value.trim().toUpperCase();
      column_type = cur ? { kind: "money", default_currency: cur } : { kind: "money" };
    } else if (k === "enum") {
      const values = enumInput.value.split(",").map((s) => s.trim()).filter(Boolean);
      if (!values.length) throw new Error(`Enum column “${name}” needs at least one allowed value.`);
      column_type = { kind: "enum", values };
    } else if (k === "entity_ref" || k === "multi_entity_ref") {
      const target_types = targetTypeBoxes.filter((b) => b.input.checked).map((b) => b.name);
      column_type = target_types.length ? { kind: k, target_types } : { kind: k };
    } else if (k === "row_ref") {
      if (!targetTableSel.value) throw new Error(`Row reference column “${name}” needs a target table.`);
      column_type = { kind: "row_ref", target_table: targetTableSel.value };
    } else {
      column_type = { kind: k };
    }
    const def = {
      name,
      column_type,
      required: requiredBox.input.checked,
    };
    if (descInput.value.trim()) def.description = descInput.value.trim();
    return def;
  };

  return { element: node, read };
}

function openCreateTableModal(allTables) {
  const titleInput = el("input", { type: "text", required: true, maxlength: 300, placeholder: "Renovation Payments" });
  const slugInput = el("input", { type: "text", class: "path", required: true, maxlength: 63, placeholder: "renovation-payments" });
  let slugEdited = false;
  slugInput.addEventListener("input", () => {
    slugEdited = true;
  });
  titleInput.addEventListener("input", () => {
    if (!slugEdited) {
      slugInput.value = slugify(titleInput.value, "-");
    }
  });

  const descInput = el("input", { type: "text", placeholder: "Optional description" });
  const sensitiveBox = checkbox("Sensitive (restricts queries & Ask synthesis to allow_sensitive models)", false);
  const policySel = select(
    [
      ["pending_review", "Pending review (safe default)"],
      ["auto_apply", "Auto-apply (owner-direct captures apply with 1-click undo)"],
    ],
    "pending_review",
  );

  const entryTypeList = (state.session && state.session.entry_types) || [];
  const colHost = el("div", { class: "stack-sm" });
  const colBuilders = [];

  const addCol = (initial = null) => {
    const builder = createColumnBuilderRow(allTables, entryTypeList, initial, () => {
      const idx = colBuilders.indexOf(builder);
      if (idx >= 0 && colBuilders.length > 1) {
        colBuilders.splice(idx, 1);
        builder.element.remove();
      }
    });
    colBuilders.push(builder);
    colHost.append(builder.element);
  };
  addCol({ name: "item", column_type: { kind: "text" }, required: true });
  addCol({ name: "amount", column_type: { kind: "money", default_currency: "USD" }, required: true });

  const addColBtn = el("button", { type: "button", class: "small", onclick: () => addCol() }, svgIcon("plus", 13), "Add Column");
  const msg = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, "Create Table");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, msg, async () => {
          const slug = slugInput.value.trim();
          if (!isValidTableSlug(slug)) {
            throw new Error("Slug must start with a–z and contain only lowercase letters, digits, '-' or '_'.");
          }
          const columns = colBuilders.map((b) => b.read());
          const created = await api("POST", "/v1/tables", {
            slug,
            title: titleInput.value.trim(),
            description: descInput.value.trim(),
            sensitive: sensitiveBox.input.checked,
            review_policy: policySel.value,
            columns,
          });
          modal.close();
          toast("success", `Created table “${created.title}”.`);
          navigate(`#/tables/${encodeURIComponent(created.slug)}`);
        });
      },
    },
    el("div", { class: "row" }, labelled("Title", titleInput), labelled("Slug", slugInput), labelled("Review policy", policySel)),
    labelled("Description", descInput),
    sensitiveBox.label,
    el("div", { class: "section-head mt-xs" }, el("h3", null, "Columns"), addColBtn),
    colHost,
    msg,
    el("div", { class: "actions end" }, submit),
  );

  const modal = openModal({ title: "New Relational Table", body: form, wide: true });
}

// ---------------------------------------------------------------------------
// Schema Drawer / Modal

function openSchemaModal(schema, allTables) {
  const entryTypeList = (state.session && state.session.entry_types) || [];
  const msg = el("div");

  // Metadata edit
  const titleInput = el("input", { type: "text", value: schema.title, required: true });
  const descInput = el("input", { type: "text", value: schema.description || "" });
  const sensitiveBox = checkbox("Sensitive", Boolean(schema.sensitive));
  const policySel = select(
    [
      ["pending_review", "Pending review"],
      ["auto_apply", "Auto-apply"],
    ],
    schema.review_policy,
  );
  const saveMetaBtn = el("button", { type: "submit", class: "small primary" }, "Update Table Settings");

  const metaForm = el(
    "form",
    {
      class: "card-subtle stack-sm",
      onsubmit: (e) => {
        e.preventDefault();
        busy(saveMetaBtn, msg, async () => {
          await api("PATCH", `/v1/tables/${encodeURIComponent(schema.slug)}`, {
            ops: [
              {
                op: "update_metadata",
                title: titleInput.value.trim(),
                description: descInput.value,
                sensitive: sensitiveBox.input.checked,
                review_policy: policySel.value,
              },
            ],
          });
          modal.close();
          toast("success", "Table settings updated.");
          state.render();
        });
      },
    },
    el("div", { class: "row" }, labelled("Title", titleInput), labelled("Review policy", policySel)),
    labelled("Description", descInput),
    sensitiveBox.label,
    el("div", { class: "actions" }, saveMetaBtn),
  );

  // Existing columns list with rename / deprecate
  const colsList = el(
    "div",
    { class: "stack-sm" },
    schema.columns.map((col) => {
      const renameBtn = el("button", { type: "button", class: "small" }, "Rename");
      const deprecateBtn = !col.deprecated
        ? el("button", { type: "button", class: "small danger" }, "Deprecate")
        : null;
      const row = el(
        "div",
        { class: "op-item between" },
        el(
          "div",
          { class: "row-inline" },
          el("strong", { class: "path" }, col.name),
          badge(colKind(col), "accent"),
          col.required ? badge("required", "warning") : null,
          col.deprecated ? badge("deprecated") : null,
        ),
        el("div", { class: "actions" }, renameBtn, deprecateBtn),
      );
      renameBtn.addEventListener("click", () => {
        const nextName = prompt(`Rename column “${col.name}” to:`, col.name);
        if (!nextName || nextName.trim() === col.name) return;
        busy(renameBtn, msg, async () => {
          await api("PATCH", `/v1/tables/${encodeURIComponent(schema.slug)}`, {
            ops: [{ op: "rename_column", from: col.name, to: nextName.trim() }],
          });
          modal.close();
          toast("success", `Renamed column to ${nextName.trim()}.`);
          state.render();
        });
      });
      if (deprecateBtn) {
        deprecateBtn.addEventListener("click", async () => {
          if (await confirmDialog({ title: "Deprecate column?", message: `Hide column “${col.name}” from new entries? Existing data is preserved.` })) {
            await busy(deprecateBtn, msg, async () => {
              await api("PATCH", `/v1/tables/${encodeURIComponent(schema.slug)}`, {
                ops: [{ op: "deprecate_column", column: col.name }],
              });
              modal.close();
              toast("success", `Deprecated ${col.name}.`);
              state.render();
            });
          }
        });
      }
      return row;
    }),
  );

  // Add new column
  const newColBuilder = createColumnBuilderRow(allTables, entryTypeList, null, null);
  const addColBtn = el(
    "button",
    {
      type: "button",
      class: "small primary",
      onclick: () =>
        busy(addColBtn, msg, async () => {
          const column = newColBuilder.read();
          await api("PATCH", `/v1/tables/${encodeURIComponent(schema.slug)}`, {
            ops: [{ op: "add_column", column }],
          });
          modal.close();
          toast("success", `Added column ${column.name}.`);
          state.render();
        }),
    },
    "Add Column to Schema",
  );

  // Archive table
  const archiveBtn =
    schema.status === "active"
      ? el(
          "button",
          {
            type: "button",
            class: "small danger",
            onclick: async () => {
              if (await confirmDialog({ title: "Archive table?", message: `Archive “${schema.title}” (${schema.slug})?` })) {
                await busy(archiveBtn, msg, async () => {
                  await api("DELETE", `/v1/tables/${encodeURIComponent(schema.slug)}`);
                  modal.close();
                  toast("success", "Table archived.");
                  navigate("#/tables");
                });
              }
            },
          },
          "Archive Table",
        )
      : null;

  const modal = openModal({
    title: `Schema: ${schema.title}`,
    wide: true,
    body: el(
      "div",
      { class: "stack" },
      metaForm,
      el("h4", null, "Columns"),
      colsList,
      el("h4", null, "Add Column"),
      newColBuilder.element,
      el("div", { class: "actions" }, addColBtn),
      msg,
    ),
    footer: archiveBtn ? [archiveBtn] : null,
  });
}

// ---------------------------------------------------------------------------
// Add / Edit Row Modal with Type-Appropriate Inputs

function buildTypedFieldControl(col, initialVal) {
  const kind = colKind(col);
  if (kind === "bool") {
    const box = checkbox(col.description || "Checked", Boolean(initialVal));
    return {
      element: box.label,
      read: () => box.input.checked,
    };
  }
  if (kind === "enum") {
    const vals = col.column_type.values || [];
    const options = col.required ? vals.map((v) => [v, v]) : [["", "(none)"], ...vals.map((v) => [v, v])];
    const sel = select(options, initialVal || "");
    return { element: sel, read: () => sel.value || null };
  }
  if (kind === "date") {
    const input = el("input", { type: "date", value: initialVal || "", required: col.required });
    return { element: input, read: () => input.value || null };
  }
  if (kind === "date_time") {
    const input = el("input", { type: "datetime-local", value: toLocalDateTimeInput(initialVal), required: col.required });
    return {
      element: input,
      read: () => (input.value ? new Date(input.value).toISOString() : null),
    };
  }
  if (kind === "integer") {
    const input = el("input", { type: "number", step: "1", value: initialVal !== null && initialVal !== undefined ? String(initialVal) : "", required: col.required });
    return {
      element: input,
      read: () => {
        if (!input.value.trim()) return null;
        const n = Number.parseInt(input.value, 10);
        if (Number.isNaN(n)) throw new Error(`${col.name} must be an integer.`);
        return n;
      },
    };
  }
  if (kind === "decimal") {
    const input = el("input", { type: "number", step: "any", value: initialVal !== null && initialVal !== undefined ? String(initialVal) : "", required: col.required });
    return {
      element: input,
      read: () => {
        if (!input.value.trim()) return null;
        const n = Number.parseFloat(input.value);
        if (!Number.isFinite(n)) throw new Error(`${col.name} must be a finite number.`);
        return n;
      },
    };
  }
  if (kind === "money") {
    const defaultCur = (col.column_type && col.column_type.default_currency) || "USD";
    const initAmt = initialVal && typeof initialVal === "object" ? initialVal.amount : initialVal;
    const initCur = (initialVal && typeof initialVal === "object" && initialVal.currency) || defaultCur;
    const amtInput = el("input", { type: "number", step: "any", value: initAmt !== null && initAmt !== undefined ? String(initAmt) : "", placeholder: "0.00", required: col.required });
    const curInput = el("input", { type: "text", maxlength: 3, value: initCur, placeholder: "USD" });
    return {
      element: el("div", { class: "row-inline" }, el("div", { class: "grow-2" }, amtInput), el("div", { class: "grow" }, curInput)),
      read: () => {
        if (!amtInput.value.trim()) return null;
        const amount = Number.parseFloat(amtInput.value);
        if (!Number.isFinite(amount)) throw new Error(`${col.name} amount must be a number.`);
        const currency = (curInput.value.trim() || defaultCur).toUpperCase();
        return { amount, currency };
      },
    };
  }
  if (kind === "entity_ref") {
    const picker = entityPicker(initialVal || "", {
      targetTypes: col.column_type.target_types || [],
      required: col.required,
    });
    return {
      element: picker.element,
      read: () => picker.input.value.trim() || null,
    };
  }
  if (kind === "multi_entity_ref") {
    const ids = Array.isArray(initialVal) ? [...initialVal] : [];
    const chipsHost = el("div", { class: "capture-chips" });
    const renderChips = () => {
      setChildren(
        chipsHost,
        ids.map((id, idx) =>
          el(
            "span",
            { class: "chip" },
            cachedEntityTitle(id) || id,
            el(
              "button",
              {
                type: "button",
                onclick: () => {
                  ids.splice(idx, 1);
                  renderChips();
                },
              },
              "×",
            ),
          ),
        ),
      );
    };
    const picker = entityPicker("", {
      targetTypes: col.column_type.target_types || [],
      placeholder: "Search entity to add…",
      onSelect: (hit) => {
        if (!ids.includes(hit.entry_id)) {
          ids.push(hit.entry_id);
          renderChips();
        }
        picker.input.value = "";
      },
    });
    renderChips();
    return {
      element: el("div", { class: "stack-sm" }, picker.element, chipsHost),
      read: () => (ids.length ? ids : col.required ? [] : null),
    };
  }
  if (kind === "attachment") {
    let currentRef = initialVal || null;
    const status = el("div", { class: "row-inline" });
    const fileInput = el("input", { type: "file", hidden: true });
    const paint = () => {
      setChildren(
        status,
        currentRef
          ? el(
              "span",
              { class: "chip" },
              svgIcon("paperclip", 12),
              currentRef.slice(0, 22) + "…",
              el(
                "button",
                {
                  type: "button",
                  onclick: () => {
                    currentRef = null;
                    paint();
                  },
                },
                "×",
              ),
            )
          : null,
        el("button", { type: "button", class: "small", onclick: () => fileInput.click() }, currentRef ? "Replace file" : "Upload file"),
      );
    };
    fileInput.addEventListener("change", async () => {
      const f = fileInput.files[0];
      if (!f) return;
      if (f.size > MAX_FILE_BYTES) {
        toast("error", `${f.name} (${formatFileSize(f.size)}) exceeds 25 MiB limit.`);
        return;
      }
      try {
        const meta = await apiUpload(`/v1/attachments?${new URLSearchParams({ filename: f.name })}`, f);
        currentRef = meta.attachment_ref;
        paint();
      } catch (err) {
        toast("error", err.message);
      }
      fileInput.value = "";
    });
    paint();
    return {
      element: el("div", null, fileInput, status),
      read: () => currentRef,
    };
  }

  // text or row_ref
  const input = el("input", {
    type: "text",
    class: kind === "row_ref" ? "path" : "",
    value: initialVal !== null && initialVal !== undefined ? String(initialVal) : "",
    placeholder: kind === "row_ref" ? `row_… (${col.column_type.target_table || ""})` : "",
    required: col.required,
  });
  return { element: input, read: () => input.value.trim() || null };
}

function openRowModal(schema, existingRow, prefillEntity, onSaved) {
  const isNew = !existingRow;
  const visibleCols = schema.columns.filter((c) => !c.deprecated);
  const controls = new Map();
  for (const col of visibleCols) {
    let init = existingRow ? existingRow[col.name] : null;
    if (isNew && prefillEntity && colKind(col) === "entity_ref" && !init) {
      init = prefillEntity;
    }
    controls.set(col.name, buildTypedFieldControl(col, init));
  }

  const msg = el("div");
  const saveBtn = el("button", { type: "submit", class: "primary" }, isNew ? "Add Row" : "Save Row");
  const archiveBtn =
    !isNew && existingRow._status !== "archived"
      ? el(
          "button",
          {
            type: "button",
            class: "danger",
            onclick: async () => {
              if (await confirmDialog({ title: "Archive row?", message: `Archive row ${existingRow._row_id}?` })) {
                await busy(archiveBtn, msg, async () => {
                  await api("DELETE", `/v1/tables/${encodeURIComponent(schema.slug)}/rows/${encodeURIComponent(existingRow._row_id)}`);
                  modal.close();
                  toast("success", "Row archived.");
                  await onSaved();
                });
              }
            },
          },
          "Archive Row",
        )
      : null;

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(saveBtn, msg, async () => {
          const cells = {};
          for (const col of visibleCols) {
            const val = controls.get(col.name).read();
            if (isNew) {
              if (val !== null) cells[col.name] = val;
            } else {
              cells[col.name] = val;
            }
          }
          if (isNew) {
            await api("POST", `/v1/tables/${encodeURIComponent(schema.slug)}/rows`, { cells });
            toast("success", "Row added.");
          } else {
            await api("PATCH", `/v1/tables/${encodeURIComponent(schema.slug)}/rows/${encodeURIComponent(existingRow._row_id)}`, { cells });
            toast("success", "Row updated.");
          }
          modal.close();
          await onSaved();
        });
      },
    },
    visibleCols.map((col) =>
      labelled(
        `${col.name}${col.required ? " *" : ""}`,
        controls.get(col.name).element,
        col.description || colKind(col).replaceAll("_", " "),
      ),
    ),
    msg,
    el(
      "div",
      { class: "actions between" },
      archiveBtn || el("span"),
      saveBtn,
    ),
  );

  const modal = openModal({
    title: isNew ? `Add Row to ${schema.title}` : `Edit Row (${existingRow._row_id.slice(0, 12)}…)`,
    body: form,
  });
}

// ---------------------------------------------------------------------------
// Tables View

export async function tablesView(route) {
  const showArchivedTables = route.query.has("archived_tables");
  const tablesRes = await api("GET", `/v1/tables${showArchivedTables ? "?include_archived=true" : ""}`);
  const tables = tablesRes.tables || [];

  const activeSlug = route.segments[0] || (tables[0] ? tables[0].slug : "");
  const highlightRowId = route.query.get("highlight") || "";
  const prefillEntity = route.query.get("prefill_entity") || "";
  const showArchivedRows = route.query.has("archived");

  const rowCounts = new Map();
  const countBadges = new Map();

  // Sidebar
  const sidebar = el(
    "aside",
    { class: "tables-sidebar" },
    el(
      "div",
      { class: "row-inline between pad-head" },
      el("strong", { class: "text-muted-label" }, "TABLES"),
      el(
        "button",
        { type: "button", class: "small", onclick: () => openCreateTableModal(tables) },
        svgIcon("plus", 13),
        "New",
      ),
    ),
    el(
      "div",
      { class: "table-nav-list" },
      tables.map((t) => {
        const countSpan = badge("…");
        countBadges.set(t.slug, countSpan);
        return el(
          "a",
          {
            class: "table-nav-item",
            href: `#/tables/${encodeURIComponent(t.slug)}`,
            "aria-current": t.slug === activeSlug ? "page" : null,
          },
          el("span", { class: "truncate" }, t.title),
          el(
            "span",
            { class: "table-nav-meta" },
            t.sensitive ? svgIcon("lock", 12) : null,
            t.review_policy === "auto_apply" ? badge("auto", "accent") : null,
            countSpan,
          ),
        );
      }),
    ),
  );

  // Mobile table picker
  const mobileSelect = select(
    tables.map((t) => [t.slug, t.title]),
    activeSlug,
    { "aria-label": "Select table" },
  );
  mobileSelect.addEventListener("change", () => navigate(`#/tables/${encodeURIComponent(mobileSelect.value)}`));
  const mobilePicker = el(
    "div",
    { class: "tables-mobile-picker" },
    el("div", { class: "grow" }, mobileSelect),
    el("button", { type: "button", class: "small primary", onclick: () => openCreateTableModal(tables) }, svgIcon("plus", 14), "New Table"),
  );

  // Background fetch row counts for sidebar badges
  Promise.all(
    tables.map(async (t) => {
      try {
        const q = await api("POST", "/v1/tables/query", {
          from: t.slug,
          select: [{ agg: "count", alias: "cnt" }],
          limit: 1,
        });
        const cnt = q.rows && q.rows[0] ? q.rows[0].cnt : 0;
        rowCounts.set(t.slug, cnt);
        const badgeNode = countBadges.get(t.slug);
        if (badgeNode) badgeNode.textContent = String(cnt);
      } catch {
        const badgeNode = countBadges.get(t.slug);
        if (badgeNode) badgeNode.textContent = "?";
      }
    }),
  );

  if (!activeSlug) {
    return el(
      "div",
      { class: "stack" },
      viewHeader(
        "Tables",
        "Typed relational tables in memory.turso.",
        el("button", { type: "button", class: "primary small", onclick: () => openCreateTableModal(tables) }, svgIcon("plus", 14), "New Table"),
      ),
      emptyState("No relational tables yet", "Create your first table to track expenses, budgets, habits, or contacts."),
    );
  }

  const schema = tables.find((t) => t.slug === activeSlug) || (await api("GET", `/v1/tables/${encodeURIComponent(activeSlug)}`));
  const visibleCols = schema.columns.filter((c) => !c.deprecated);

  let sortColumn = "_created_at";
  let sortDir = "asc";
  let filterText = "";
  let currentRows = [];

  const gridHost = el("div", null, spinnerNotice("Loading rows…"));
  const filterInput = el("input", { type: "search", placeholder: "Filter rows…", "aria-label": "Filter rows" });
  const archivedBox = checkbox("Show archived", showArchivedRows);
  archivedBox.input.addEventListener("change", () => {
    navigate(routeHref(`tables/${encodeURIComponent(schema.slug)}`, { archived: archivedBox.input.checked }));
  });

  const renderGrid = () => {
    const q = filterText.trim().toLowerCase();
    let rows = currentRows.filter((row) => {
      if (!q) return true;
      return Object.values(row).some((val) => {
        if (val === null || val === undefined) return false;
        if (typeof val === "string" && val.startsWith("ent_")) {
          const title = cachedEntityTitle(val) || "";
          if (title.toLowerCase().includes(q)) return true;
        }
        return (typeof val === "object" ? JSON.stringify(val) : String(val)).toLowerCase().includes(q);
      });
    });

    // If sorted on a non-SQL-orderable column, sort client-side
    const activeColDef = visibleCols.find((c) => c.name === sortColumn);
    if (activeColDef && !ORDERABLE_KINDS.has(colKind(activeColDef))) {
      rows = [...rows].sort((a, b) => {
        const av = String(a[sortColumn] ?? "").toLowerCase();
        const bv = String(b[sortColumn] ?? "").toLowerCase();
        const cmp = av < bv ? -1 : av > bv ? 1 : 0;
        return sortDir === "asc" ? cmp : -cmp;
      });
    }

    const headRow = el(
      "tr",
      null,
      visibleCols.map((col) => {
        const isNum = ["integer", "decimal", "money"].includes(colKind(col));
        return el(
          "th",
          { class: isNum ? "num" : null },
          el(
            "button",
            {
              type: "button",
              class: "sort-btn",
              onclick: () => {
                if (sortColumn === col.name) sortDir = sortDir === "asc" ? "desc" : "asc";
                else {
                  sortColumn = col.name;
                  sortDir = "asc";
                }
                if (ORDERABLE_KINDS.has(colKind(col))) {
                  loadRows();
                } else {
                  renderGrid();
                }
              },
            },
            `${col.name}${sortColumn === col.name ? (sortDir === "asc" ? " ▲" : " ▼") : ""}`,
          ),
        );
      }),
      showArchivedRows ? el("th", null, "Status") : null,
    );

    const renderCell = (col, val) => {
      const k = colKind(col);
      if (val === null || val === undefined) return el("span", { class: "hint" }, "—");
      if (k === "money") return formatMoneyValue(col, val);
      if (k === "integer") return Number(val).toLocaleString();
      if (k === "decimal") return Number(val).toLocaleString(undefined, { maximumFractionDigits: col.column_type.scale ?? 2 });
      if (k === "bool") return val ? "✓" : "—";
      if (k === "enum") return badge(String(val), "accent");
      if (k === "entity_ref" && typeof val === "string") {
        return el(
          "a",
          {
            class: "entity-chip",
            href: entryHref(val),
            onclick: (e) => e.stopPropagation(),
          },
          cachedEntityTitle(val) || val,
        );
      }
      if (k === "multi_entity_ref" && Array.isArray(val)) {
        return el(
          "div",
          { class: "pill-bar" },
          val.map((id) =>
            el(
              "a",
              { class: "entity-chip", href: entryHref(id), onclick: (e) => e.stopPropagation() },
              cachedEntityTitle(id) || id,
            ),
          ),
        );
      }
      if (k === "attachment" && typeof val === "string") {
        return el(
          "button",
          {
            type: "button",
            class: "small",
            onclick: (e) => {
              e.stopPropagation();
              openAttachment(val);
            },
          },
          svgIcon("paperclip", 12),
          "View",
        );
      }
      if (k === "row_ref") return el("span", { class: "path" }, String(val));
      if (k === "date_time") return new Date(val).toLocaleString();
      return String(val);
    };

    const bodyRows = rows.map((row) =>
      el(
        "tr",
        {
          class: highlightRowId && row._row_id === highlightRowId ? "highlight-row" : null,
          onclick: () => openRowModal(schema, row, "", loadRows),
        },
        visibleCols.map((col) => {
          const isNum = ["integer", "decimal", "money"].includes(colKind(col));
          return el("td", { class: isNum ? "num" : null }, renderCell(col, row[col.name]));
        }),
        showArchivedRows ? el("td", null, badge(row._status || "active")) : null,
      ),
    );

    const hasNumeric = visibleCols.some((c) => ["integer", "decimal", "money"].includes(colKind(c)));
    const footer =
      hasNumeric && rows.length
        ? el(
            "tfoot",
            null,
            el(
              "tr",
              null,
              visibleCols.map((col, idx) => {
                const k = colKind(col);
                if (k === "integer" || k === "decimal") {
                  const total = rows.reduce((sum, r) => sum + (Number(r[col.name]) || 0), 0);
                  return el("td", { class: "num" }, k === "integer" ? total.toLocaleString() : total.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 }));
                }
                if (k === "money") {
                  const byCur = new Map();
                  for (const r of rows) {
                    const v = r[col.name];
                    if (v && typeof v === "object" && typeof v.amount === "number") {
                      const cur = v.currency || (col.column_type && col.column_type.default_currency) || "";
                      byCur.set(cur, (byCur.get(cur) || 0) + v.amount);
                    }
                  }
                  const summary = [...byCur.entries()].map(([cur, amt]) => formatMoneyValue({ column_type: { default_currency: cur } }, { amount: amt, currency: cur })).join(" + ");
                  return el("td", { class: "num" }, summary || "0.00");
                }
                return el("td", null, idx === 0 ? `Total (${rows.length})` : "");
              }),
              showArchivedRows ? el("td") : null,
            ),
          )
        : null;

    setChildren(
      gridHost,
      rows.length
        ? el(
            "div",
            { class: "table-wrap" },
            el("table", { class: "data-table" }, el("thead", null, headRow), el("tbody", null, bodyRows), footer),
          )
        : emptyState("No rows yet", "Click + Add Row or capture a note in Today to populate this table."),
    );
  };

  const loadRows = async () => {
    const querySpec = {
      from: schema.slug,
      include_archived: showArchivedRows,
      limit: 500,
    };
    const colDef = visibleCols.find((c) => c.name === sortColumn);
    if (sortColumn === "_created_at" || (colDef && ORDERABLE_KINDS.has(colKind(colDef)))) {
      querySpec.order_by = [{ target: { column: sortColumn }, direction: sortDir }];
    }
    const res = await api("POST", "/v1/tables/query", querySpec);
    currentRows = res.rows || [];
    const entityIds = [];
    for (const r of currentRows) {
      for (const col of visibleCols) {
        const k = colKind(col);
        if (k === "entity_ref" && typeof r[col.name] === "string") entityIds.push(r[col.name]);
        if (k === "multi_entity_ref" && Array.isArray(r[col.name])) entityIds.push(...r[col.name]);
      }
    }
    await resolveEntityTitles(entityIds);
    renderGrid();
  };

  filterInput.addEventListener("input", () => {
    filterText = filterInput.value;
    renderGrid();
  });

  await loadRows();

  if (prefillEntity) {
    setTimeout(() => openRowModal(schema, null, prefillEntity, loadRows), 50);
  }

  const workspace = el(
    "section",
    { class: "stack min-w-0" },
    viewHeader(
      schema.title,
      schema.description || null,
      el(
        "button",
        { type: "button", class: "small primary", onclick: () => openRowModal(schema, null, "", loadRows) },
        svgIcon("plus", 13),
        "Add Row",
      ),
      el(
        "button",
        {
          type: "button",
          class: "small",
          onclick: () => downloadBlob(`${schema.slug}.csv`, buildCsv(schema, currentRows), "text/csv;charset=utf-8"),
        },
        svgIcon("download", 13),
        "Export CSV",
      ),
      el("button", { type: "button", class: "small", onclick: () => openSchemaModal(schema, tables) }, "Schema"),
    ),
    el(
      "div",
      { class: "meta mt-neg-sm" },
      el("span", { class: "path" }, schema.slug),
      schema.sensitive ? badge("sensitive", "sensitive", "lock") : null,
      badge(schema.review_policy === "auto_apply" ? "auto apply" : "pending review", schema.review_policy === "auto_apply" ? "accent" : ""),
      schema.status !== "active" ? badge(schema.status, "warning") : null,
    ),
    el("div", { class: "row-inline" }, el("div", { class: "grow-min-200" }, filterInput), archivedBox.label),
    gridHost,
  );

  return el("div", null, mobilePicker, el("div", { class: "tables-layout" }, sidebar, workspace));
}
