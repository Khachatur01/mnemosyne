// Mnemosyne v2 web UI views: Tables, Entity Dossier slices, ChangeSets,
// Briefing, and Ask. Loaded after app.js, whose DOM helpers (`element`,
// `api`, `badge`, `notice`, `busy`, `sectionCard`, `renderMarkdown`, etc.)
// it uses. Entry/table text is only ever inserted as text nodes — never `innerHTML`.
"use strict";

// ---------------------------------------------------------------------------
// Shared formatting helpers

function formatCellNode(column, value) {
  if (value === null || value === undefined) {
    return element("span", { class: "hint" }, "—");
  }
  const kind = column.column_type && column.column_type.kind;
  if (kind === "money" && typeof value === "object") {
    return `${value.amount} ${value.currency || ""}`.trim();
  }
  if (kind === "entity_ref" && typeof value === "string") {
    return entryLink(value, value);
  }
  if (kind === "multi_entity_ref" && Array.isArray(value)) {
    return value.map((id, idx) => [idx ? ", " : "", entryLink(id, id)]);
  }
  if (kind === "bool") {
    return value ? "true" : "false";
  }
  if (typeof value === "object") {
    return JSON.stringify(value);
  }
  return String(value);
}

function cellComparisonValue(column, value) {
  if (value === null || value === undefined) {
    return "";
  }
  const kind = column.column_type && column.column_type.kind;
  if (kind === "money" && typeof value === "object") {
    return Number(value.amount) || 0;
  }
  if (kind === "integer" || kind === "decimal") {
    return Number(value) || 0;
  }
  return String(value).toLowerCase();
}

function parseCellInput(column, rawValue) {
  const kind = column.column_type && column.column_type.kind;
  if (kind === "bool") {
    return Boolean(rawValue);
  }
  const text = String(rawValue ?? "").trim();
  if (!text) {
    return null;
  }
  if (kind === "integer") {
    const parsed = Number.parseInt(text, 10);
    if (Number.isNaN(parsed)) {
      throw new Error(`Column ${column.name} requires an integer.`);
    }
    return parsed;
  }
  if (kind === "decimal") {
    const parsed = Number.parseFloat(text);
    if (!Number.isFinite(parsed)) {
      throw new Error(`Column ${column.name} requires a number.`);
    }
    return parsed;
  }
  if (kind === "money") {
    const parts = text.split(/\s+/);
    const amount = Number.parseFloat(parts[0]);
    if (!Number.isFinite(amount)) {
      throw new Error(`Column ${column.name} requires an amount (e.g. "125.50 USD").`);
    }
    if (parts[1]) {
      return { amount, currency: parts[1].toUpperCase() };
    }
    if (column.column_type.default_currency) {
      return { amount, currency: column.column_type.default_currency };
    }
    return amount;
  }
  if (kind === "multi_entity_ref") {
    return text
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
  }
  return text;
}

function buildCellControl(column, initialValue) {
  const kind = column.column_type && column.column_type.kind;
  if (kind === "bool") {
    const input = element("input", { type: "checkbox", checked: Boolean(initialValue) });
    return {
      control: input,
      read: () => input.checked,
    };
  }
  if (kind === "enum") {
    const values = column.column_type.values || [];
    const options = column.required ? values.map((v) => [v, v]) : [["", "(none)"], ...values.map((v) => [v, v])];
    const sel = select(options, initialValue || "");
    return {
      control: sel,
      read: () => sel.value || null,
    };
  }
  if (kind === "date") {
    const input = element("input", { type: "date", value: initialValue || "" });
    return { control: input, read: () => parseCellInput(column, input.value) };
  }
  let initialText = "";
  if (initialValue !== null && initialValue !== undefined) {
    if (kind === "money" && typeof initialValue === "object") {
      initialText = `${initialValue.amount} ${initialValue.currency || ""}`.trim();
    } else if (Array.isArray(initialValue)) {
      initialText = initialValue.join(", ");
    } else {
      initialText = String(initialValue);
    }
  }
  const placeholder =
    kind === "money"
      ? `Amount${column.column_type.default_currency ? ` (${column.column_type.default_currency})` : " + CUR"}`
      : kind === "entity_ref"
        ? "ent_..."
        : kind === "row_ref"
          ? "row_..."
          : "";
  const input = element("input", {
    type: kind === "integer" || kind === "decimal" ? "number" : "text",
    step: kind === "decimal" ? "any" : null,
    value: initialText,
    placeholder,
  });
  return { control: input, read: () => parseCellInput(column, input.value) };
}

function renderDossierTableSlice(slice) {
  const columns = slice.table.columns || [];
  const head = element(
    "tr",
    null,
    columns.map((col) => element("th", null, col.name)),
    element("th", null, "Row ID"),
  );
  const bodyRows = (slice.rows || []).map((row) =>
    element(
      "tr",
      null,
      columns.map((col) => element("td", null, formatCellNode(col, row.cells[col.name]))),
      element("td", { class: "path" }, row.row_id),
    ),
  );
  return element(
    "div",
    { class: "stack" },
    element(
      "div",
      { class: "view-header" },
      element("h4", null, slice.table.title),
      element("a", { href: `#/tables/${encodeURIComponent(slice.table.slug)}` }, `Open ${slice.table.slug}`),
    ),
    element(
      "div",
      { class: "table-wrap" },
      element("table", { class: "data-table" }, element("thead", null, head), element("tbody", null, bodyRows)),
    ),
  );
}

// ---------------------------------------------------------------------------
// Tables View

function escapeCsvField(raw) {
  const str = raw === null || raw === undefined ? "" : String(raw);
  if (/[",\r\n]/.test(str)) {
    return `"${str.replaceAll('"', '""')}"`;
  }
  return str;
}

function buildTableCsv(schema, rows) {
  const headers = ["_row_id", "_status", "_created_at", "_updated_at", "_source"];
  for (const col of schema.columns) {
    headers.push(col.name);
    if (col.column_type && col.column_type.kind === "money") {
      headers.push(`${col.name}_currency`);
    }
  }
  const lines = [headers.map(escapeCsvField).join(",")];
  for (const row of rows) {
    const vals = [row._row_id, row._status, row._created_at, row._updated_at, row._source || ""];
    for (const col of schema.columns) {
      const val = row[col.name];
      if (col.column_type && col.column_type.kind === "money") {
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

function downloadCsv(filename, csvText) {
  const blob = new Blob([csvText], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = element("a", { href: url, download: filename });
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function createTableForm() {
  const slugInput = element("input", { type: "text", class: "path", required: true, placeholder: "renovation-payments" });
  const titleInput = element("input", { type: "text", required: true, placeholder: "Renovation Payments" });
  const descInput = element("input", { type: "text", placeholder: "Optional description" });
  const sensitiveBox = checkbox("Sensitive (requires allow_sensitive model)", false);
  const policySelect = select(
    [["pending_review", "Pending review"], ["auto_apply", "Auto-apply (owner-direct)"]],
    "pending_review",
  );
  const colsInput = element("textarea", {
    required: true,
    value: JSON.stringify(
      [
        { name: "item", column_type: { kind: "text" }, required: true },
        { name: "amount", column_type: { kind: "money", default_currency: "USD" }, required: true },
      ],
      null,
      2,
    ),
  });
  const msg = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Create table");
  return element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, msg, async () => {
          const columns = JSON.parse(colsInput.value);
          const created = await api("POST", "/v1/tables", {
            slug: slugInput.value.trim(),
            title: titleInput.value.trim(),
            description: descInput.value.trim(),
            sensitive: sensitiveBox.input.checked,
            review_policy: policySelect.value,
            columns,
          });
          setFlash("success", `Created table ${created.slug}.`);
          navigate(`#/tables/${encodeURIComponent(created.slug)}`);
        });
      },
    },
    element("div", { class: "row" }, labelled("Slug", slugInput), labelled("Title", titleInput), labelled("Review policy", policySelect)),
    labelled("Description", descInput),
    sensitiveBox.label,
    labelled("Columns (JSON array)", colsInput),
    element("div", { class: "actions" }, submit),
    msg,
  );
}

async function tableDetailView(slug, route) {
  const showArchived = route.query.has("archived");
  const [schema, queryRes] = await Promise.all([
    api("GET", `/v1/tables/${encodeURIComponent(slug)}`),
    api("POST", "/v1/tables/query", { from: slug, include_archived: showArchived, limit: 500 }),
  ]);

  let filterText = "";
  let sortColumn = "_created_at";
  let sortDir = "asc";
  let editingRowId = null;

  const filterInput = element("input", {
    type: "search",
    placeholder: "Filter rows…",
    "aria-label": "Filter rows",
  });
  const archivedBox = checkbox("Include archived", showArchived);
  archivedBox.input.addEventListener("change", () => {
    navigate(routeHref(`tables/${encodeURIComponent(slug)}`, { archived: archivedBox.input.checked }));
  });

  const tableHost = element("div");
  const messageArea = element("div");

  const visibleColumns = schema.columns.filter((c) => !c.deprecated);

  const filteredAndSortedRows = () => {
    const q = filterText.trim().toLowerCase();
    let rows = (queryRes.rows || []).filter((row) => {
      if (!q) {
        return true;
      }
      return Object.values(row).some((val) => {
        if (val === null || val === undefined) {
          return false;
        }
        return (typeof val === "object" ? JSON.stringify(val) : String(val)).toLowerCase().includes(q);
      });
    });
    const colDef = schema.columns.find((c) => c.name === sortColumn);
    rows = [...rows].sort((a, b) => {
      const av = colDef ? cellComparisonValue(colDef, a[sortColumn]) : String(a[sortColumn] ?? "");
      const bv = colDef ? cellComparisonValue(colDef, b[sortColumn]) : String(b[sortColumn] ?? "");
      const cmp = av < bv ? -1 : av > bv ? 1 : 0;
      return sortDir === "asc" ? cmp : -cmp;
    });
    return rows;
  };

  const renderTable = () => {
    const rows = filteredAndSortedRows();
    const headerRow = element(
      "tr",
      null,
      visibleColumns.map((col) =>
        element(
          "th",
          null,
          element(
            "button",
            {
              type: "button",
              class: "sort-btn",
              onclick: () => {
                if (sortColumn === col.name) {
                  sortDir = sortDir === "asc" ? "desc" : "asc";
                } else {
                  sortColumn = col.name;
                  sortDir = "asc";
                }
                renderTable();
              },
            },
            `${col.name}${sortColumn === col.name ? (sortDir === "asc" ? " ▲" : " ▼") : ""}`,
          ),
        ),
      ),
      element("th", null, "Status"),
      element("th", null, "Actions"),
    );

    const bodyRows = rows.map((row) => {
      const rowId = row._row_id;
      if (editingRowId === rowId) {
        const inputs = new Map();
        for (const col of visibleColumns) {
          inputs.set(col.name, buildCellControl(col, row[col.name]));
        }
        const saveBtn = element("button", { type: "button", class: "small primary" }, "Save");
        const cancelBtn = element("button", { type: "button", class: "small" }, "Cancel");
        saveBtn.addEventListener("click", () => {
          busy(saveBtn, messageArea, async () => {
            const cells = {};
            for (const col of visibleColumns) {
              cells[col.name] = inputs.get(col.name).read();
            }
            await api("PATCH", `/v1/tables/${encodeURIComponent(slug)}/rows/${encodeURIComponent(rowId)}`, { cells });
            setFlash("success", `Updated ${rowId}.`);
            render();
          });
        });
        cancelBtn.addEventListener("click", () => {
          editingRowId = null;
          renderTable();
        });
        return element(
          "tr",
          null,
          visibleColumns.map((col) => element("td", null, inputs.get(col.name).control)),
          element("td", null, statusBadge(row._status || "active")),
          element("td", null, element("div", { class: "actions" }, saveBtn, cancelBtn)),
        );
      }

      const editBtn = element("button", { type: "button", class: "small" }, "Edit");
      editBtn.addEventListener("click", () => {
        editingRowId = rowId;
        renderTable();
      });
      const archiveBtn = element("button", { type: "button", class: "small danger" }, "Archive");
      archiveBtn.addEventListener("click", () => {
        if (!confirm(`Archive row ${rowId}?`)) {
          return;
        }
        busy(archiveBtn, messageArea, async () => {
          await api("DELETE", `/v1/tables/${encodeURIComponent(slug)}/rows/${encodeURIComponent(rowId)}`);
          setFlash("success", `Archived ${rowId}.`);
          render();
        });
      });

      return element(
        "tr",
        null,
        visibleColumns.map((col) => element("td", null, formatCellNode(col, row[col.name]))),
        element("td", null, statusBadge(row._status || "active")),
        element(
          "td",
          null,
          row._status === "archived" ? element("span", { class: "hint" }, "archived") : element("div", { class: "actions" }, editBtn, archiveBtn),
        ),
      );
    });

    const hasNumeric = visibleColumns.some((col) =>
      col.column_type && ["integer", "decimal", "money"].includes(col.column_type.kind),
    );
    const footer = hasNumeric
      ? element(
          "tfoot",
          null,
          element(
            "tr",
            { class: "sum-row" },
            visibleColumns.map((col, idx) => {
              const kind = col.column_type && col.column_type.kind;
              if (kind === "integer" || kind === "decimal") {
                const total = rows.reduce((sum, r) => sum + (Number(r[col.name]) || 0), 0);
                return element("td", null, kind === "integer" ? String(total) : total.toFixed(2));
              }
              if (kind === "money") {
                const byCurrency = new Map();
                for (const r of rows) {
                  const val = r[col.name];
                  if (val && typeof val === "object" && typeof val.amount === "number") {
                    const cur = val.currency || col.column_type.default_currency || "";
                    byCurrency.set(cur, (byCurrency.get(cur) || 0) + val.amount);
                  }
                }
                const summary = [...byCurrency.entries()]
                  .map(([cur, amt]) => `${amt.toFixed(2)} ${cur}`.trim())
                  .join(" + ");
                return element("td", null, summary || "0");
              }
              return element("td", null, idx === 0 ? `Sum (${rows.length} rows)` : "");
            }),
            element("td"),
            element("td"),
          ),
        )
      : null;

    tableHost.replaceChildren(
      rows.length
        ? element(
            "div",
            { class: "table-wrap" },
            element(
              "table",
              { class: "data-table" },
              element("thead", null, headerRow),
              element("tbody", null, bodyRows),
              footer,
            ),
          )
        : emptyState("No rows match."),
    );
  };

  filterInput.addEventListener("input", () => {
    filterText = filterInput.value;
    renderTable();
  });
  renderTable();

  // Inline Add Row form
  const addControls = new Map();
  for (const col of visibleColumns) {
    addControls.set(col.name, buildCellControl(col, null));
  }
  const addMsg = element("div");
  const addBtn = element("button", { type: "submit", class: "primary" }, "Add row");
  const addForm = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(addBtn, addMsg, async () => {
          const cells = {};
          for (const col of visibleColumns) {
            const val = addControls.get(col.name).read();
            if (val !== null) {
              cells[col.name] = val;
            }
          }
          await api("POST", `/v1/tables/${encodeURIComponent(slug)}/rows`, { cells });
          setFlash("success", "Row added.");
          render();
        });
      },
    },
    element("h3", null, "Add row"),
    element(
      "div",
      { class: "row" },
      visibleColumns.map((col) =>
        labelled(
          `${col.name}${col.required ? " *" : ""}`,
          addControls.get(col.name).control,
          col.description || col.column_type.kind,
        ),
      ),
    ),
    element("div", { class: "actions" }, addBtn),
    addMsg,
  );

  const csvBtn = element(
    "button",
    {
      type: "button",
      class: "small",
      onclick: () => downloadCsv(`${slug}.csv`, buildTableCsv(schema, filteredAndSortedRows())),
    },
    "Download CSV",
  );

  return element(
    "div",
    null,
    element("p", null, element("a", { href: "#/tables" }, "← All tables")),
    viewHeader(
      schema.title,
      schema.description || null,
      badge(schema.slug, "accent"),
      schema.sensitive ? badge("sensitive", "warning") : null,
      badge(schema.review_policy),
      csvBtn,
    ),
    element("div", { class: "filters" }, element("div", { class: "grow" }, filterInput), archivedBox.label),
    messageArea,
    tableHost,
    addForm,
  );
}

async function tablesView(route) {
  if (route.segments[0]) {
    return tableDetailView(route.segments[0], route);
  }
  const showArchived = route.query.has("archived");
  const archivedBox = checkbox("Include archived tables", showArchived);
  archivedBox.input.addEventListener("change", () => {
    navigate(routeHref("tables", { archived: archivedBox.input.checked }));
  });
  const response = await api("GET", `/v1/tables${showArchived ? "?include_archived=true" : ""}`);
  const tables = response.tables || [];
  return element(
    "div",
    null,
    viewHeader("Tables", "Typed relational tables in memory.turso.", archivedBox.label),
    tables.length
      ? tables.map((t) =>
          element(
            "article",
            { class: "card" },
            element("h3", null, element("a", { href: `#/tables/${encodeURIComponent(t.slug)}` }, t.title || t.slug)),
            element(
              "div",
              { class: "meta" },
              element("span", { class: "path" }, t.slug),
              badge(t.review_policy),
              t.sensitive ? badge("sensitive", "warning") : null,
              t.status !== "active" ? statusBadge(t.status) : null,
              element("span", null, `${t.columns.length} column(s)`),
            ),
            t.description ? element("p", { class: "snippet" }, t.description) : null,
          ),
        )
      : emptyState("No relational tables yet."),
    details("Create a new table", false, createTableForm()),
  );
}

// ---------------------------------------------------------------------------
// ChangeSets View

const CHANGESET_TONES = {
  needs_clarification: "warning",
  pending_review: "accent",
  applied: "success",
  reverted: "",
  rejected: "danger",
};

function renderClarificationForm(cs, question, reload) {
  const msg = element("div");
  const kind = question.kind || {};

  if (kind.kind === "ambiguous_entity") {
    const groupName = `q_${cs.id}_${question.question_id}`;
    const choices = (kind.candidates || []).map((cand, idx) => {
      const radio = element("input", {
        type: "radio",
        name: groupName,
        value: `select:${cand.entry_id}`,
        checked: idx === 0,
      });
      return {
        radio,
        label: element(
          "label",
          { class: "check" },
          radio,
          `${cand.label} (${cand.entry_id})${cand.detail ? ` — ${cand.detail}` : ""}`,
        ),
      };
    });
    const createRadio = element("input", { type: "radio", name: groupName, value: "create" });
    const skipRadio = element("input", { type: "radio", name: groupName, value: "skip" });
    const allRadios = [
      ...choices.map((c) => c.radio),
      createRadio,
      skipRadio,
    ];
    const resolveBtn = element("button", { type: "button", class: "small primary" }, "Resolve");
    resolveBtn.addEventListener("click", () => {
      const chosen = allRadios.find((r) => r.checked);
      if (!chosen) {
        return;
      }
      let answer;
      if (chosen.value.startsWith("select:")) {
        answer = { kind: "select_entity", entry_id: chosen.value.slice("select:".length) };
      } else if (chosen.value === "create") {
        answer = { kind: "create_new_entity" };
      } else {
        answer = { kind: "skip_operation" };
      }
      busy(resolveBtn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/resolve`, {
          answers: [{ question_id: question.question_id, answer }],
        });
        setFlash("success", "Clarification resolved.");
        reload();
      });
    });

    return element(
      "div",
      { class: "card stack" },
      element("strong", null, question.prompt),
      choices.map((c) => c.label),
      element("label", { class: "check" }, createRadio, `Create new entity for “${kind.mention}”`),
      element("label", { class: "check" }, skipRadio, "Skip this operation"),
      element("div", { class: "actions" }, resolveBtn),
      msg,
    );
  }

  if (kind.kind === "confirm_new_entity") {
    const createBtn = element("button", { type: "button", class: "small primary" }, `Create ${kind.proposed_type} “${kind.mention}”`);
    const skipBtn = element("button", { type: "button", class: "small" }, "Skip operation");
    const submitAnswer = (btn, answer) =>
      busy(btn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/resolve`, {
          answers: [{ question_id: question.question_id, answer }],
        });
        setFlash("success", "Clarification resolved.");
        reload();
      });
    createBtn.addEventListener("click", () => submitAnswer(createBtn, { kind: "create_new_entity" }));
    skipBtn.addEventListener("click", () => submitAnswer(skipBtn, { kind: "skip_operation" }));
    return element(
      "div",
      { class: "card stack" },
      element("strong", null, question.prompt),
      element("div", { class: "actions" }, createBtn, skipBtn),
      msg,
    );
  }

  // missing_field
  const valInput = element("input", { type: "text", placeholder: `Value for ${kind.field || "field"}`, required: true });
  const submitBtn = element("button", { type: "submit", class: "small primary" }, "Provide value");
  return element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submitBtn, msg, async () => {
          let parsed;
          try {
            parsed = JSON.parse(valInput.value);
          } catch {
            parsed = valInput.value.trim();
          }
          await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/resolve`, {
            answers: [{ question_id: question.question_id, answer: { kind: "provide_field", value: parsed } }],
          });
          setFlash("success", "Field value provided.");
          reload();
        });
      },
    },
    element("strong", null, question.prompt),
    valInput,
    element("div", { class: "actions" }, submitBtn),
    msg,
  );
}

function renderChangeSetCard(cs, reload) {
  const msg = element("div");
  const actions = [];

  if (cs.status === "pending_review") {
    const commitBtn = element("button", { type: "button", class: "small primary" }, "Commit");
    commitBtn.addEventListener("click", () =>
      busy(commitBtn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/commit`, {});
        setFlash("success", `Committed ${cs.id}.`);
        reload();
      }),
    );
    const rejectBtn = element("button", { type: "button", class: "small danger" }, "Reject");
    rejectBtn.addEventListener("click", () =>
      busy(rejectBtn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/reject`, {});
        setFlash("success", `Rejected ${cs.id}.`);
        reload();
      }),
    );
    actions.push(commitBtn, rejectBtn);
  } else if (cs.status === "needs_clarification") {
    const rejectBtn = element("button", { type: "button", class: "small danger" }, "Reject");
    rejectBtn.addEventListener("click", () =>
      busy(rejectBtn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/reject`, {});
        setFlash("success", `Rejected ${cs.id}.`);
        reload();
      }),
    );
    actions.push(rejectBtn);
  } else if (cs.status === "applied") {
    const undoBtn = element("button", { type: "button", class: "small danger" }, "Undo");
    undoBtn.addEventListener("click", () =>
      busy(undoBtn, msg, async () => {
        await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/revert`, {});
        setFlash("success", `Reverted ${cs.id}.`);
        reload();
      }),
    );
    actions.push(undoBtn);
  }

  const openQuestions = (cs.clarifications || []).filter((q) => !q.answer);

  return element(
    "article",
    { class: "card" },
    element("h3", null, cs.summary || cs.id),
    element(
      "div",
      { class: "meta" },
      badge(cs.status, CHANGESET_TONES[cs.status] || ""),
      element("span", { class: "path" }, cs.id),
      element("span", null, `${cs.source_kind}: ${cs.source_reference}`),
      element("span", null, formatTimestamp(cs.created_at)),
    ),
    cs.operations && cs.operations.length
      ? element(
          "ol",
          { class: "op-list" },
          cs.operations.map((op) =>
            element("li", null, badge(op.op, "accent"), " ", element("span", { class: "op-code" }, JSON.stringify(op))),
          ),
        )
      : null,
    openQuestions.length
      ? element(
          "div",
          { class: "stack" },
          openQuestions.map((q) => renderClarificationForm(cs, q, reload)),
        )
      : null,
    actions.length ? element("div", { class: "actions" }, actions) : null,
    msg,
  );
}

async function changesetsView(route) {
  const statusFilter = route.query.get("status") || "";
  const query = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String(offsetFrom(route)) });
  if (statusFilter) {
    query.set("status", statusFilter);
  }
  const response = await api("GET", `/v1/changesets?${query}`);
  const changesets = response.changesets || [];
  const reload = () => render();

  const statuses = [
    ["", "All (grouped)"],
    ["needs_clarification", "Needs clarification"],
    ["pending_review", "Pending review"],
    ["applied", "Applied"],
    ["rejected", "Rejected"],
    ["reverted", "Reverted"],
  ];
  const tabs = element(
    "nav",
    { class: "tabs", "aria-label": "ChangeSet status filter" },
    statuses.map(([val, label]) =>
      element(
        "a",
        {
          href: routeHref("changesets", val ? { status: val } : {}),
          "aria-current": statusFilter === val ? "page" : null,
        },
        label,
      ),
    ),
  );

  const body = [];
  if (!changesets.length && !offsetFrom(route)) {
    body.push(emptyState("No ChangeSets match this filter."));
  } else if (!statusFilter) {
    const groups = [
      ["needs_clarification", "Needs Clarification"],
      ["pending_review", "Pending Review"],
      ["applied", "Recently Applied (1-click Undo)"],
      ["rejected", "Rejected"],
      ["reverted", "Reverted"],
    ];
    for (const [key, heading] of groups) {
      const items = changesets.filter((c) => c.status === key);
      if (items.length) {
        body.push(element("h3", null, `${heading} (${items.length})`), items.map((cs) => renderChangeSetCard(cs, reload)));
      }
    }
  } else {
    body.push(changesets.map((cs) => renderChangeSetCard(cs, reload)));
  }

  return element(
    "div",
    null,
    viewHeader("ChangeSets", "Atomic capture bundles: resolve clarifications, commit reviews, or undo applied changes."),
    tabs,
    ...body,
    pager(response.page, changesets.length),
  );
}

// ---------------------------------------------------------------------------
// Briefing View

function triggerCard(trig, reload) {
  const msg = element("div");
  const act = (action, body, label, tone) =>
    element(
      "button",
      {
        type: "button",
        class: `small ${tone || ""}`,
        onclick: (event) =>
          busy(event.target, msg, async () => {
            await api("POST", `/v1/triggers/${encodeURIComponent(trig.trigger_id)}/${action}`, body);
            setFlash("success", `Trigger ${action} complete.`);
            reload();
          }),
      },
      label,
    );

  const isTerminal = trig.state === "done" || trig.state === "dismissed";
  return element(
    "article",
    { class: "card" },
    element("h3", null, trig.title),
    element(
      "div",
      { class: "meta" },
      badge(trig.condition && trig.condition.kind ? trig.condition.kind : "trigger", "accent"),
      badge(trig.delivery_mode),
      badge(trig.state),
      trig.next_eval_at ? element("span", null, `next: ${formatTimestamp(trig.next_eval_at)}`) : null,
      trig.context_entity_id ? entryLink(trig.context_entity_id, trig.context_entity_id) : null,
    ),
    trig.body ? element("p", { class: "snippet" }, trig.body) : null,
    msg,
    !isTerminal
      ? element(
          "div",
          { class: "actions" },
          act("done", {}, "Done", "primary"),
          act("snooze", { in: "10m" }, "Snooze 10m"),
          act("dismiss", {}, "Dismiss", "danger"),
        )
      : null,
  );
}

async function briefingView(route) {
  const scope = route.query.get("scope") || "today";
  const entityId = route.query.get("entity_id") || "";

  const scopeSelect = select(
    [["today", "Today"], ["week", "This week"], ["context", "Entity context"]],
    scope,
    { "aria-label": "Briefing scope" },
  );
  const picker = entryPicker(entityId, { "aria-label": "Entity context", placeholder: "Optional entity (ent_…)" });
  const applyBtn = element("button", { type: "submit", class: "primary" }, "Load briefing");
  const filterForm = element(
    "form",
    {
      class: "filters",
      onsubmit: (event) => {
        event.preventDefault();
        navigate(
          routeHref("briefing", {
            scope: scopeSelect.value,
            entity_id: picker.input.value.trim(),
          }),
        );
      },
    },
    labelled("Scope", scopeSelect),
    labelled("Entity context", picker.element),
    applyBtn,
  );

  const query = new URLSearchParams({ scope });
  if (entityId) {
    query.set("entity_id", entityId);
  }
  const report = await api("GET", `/v1/briefing?${query}`);
  const reload = () => render();

  return element(
    "div",
    null,
    viewHeader("Briefing", `Attention briefing for ${report.today}.`),
    filterForm,
    element("h3", null, `Due & Upcoming Push/Digest Triggers (${report.due_triggers.length})`),
    report.due_triggers.length
      ? report.due_triggers.map((t) => triggerCard(t, reload))
      : emptyState("No due triggers."),
    element("h3", null, `Context Pull-Only Triggers (${report.context_triggers.length})`),
    report.context_triggers.length
      ? report.context_triggers.map((t) => triggerCard(t, reload))
      : emptyState("No context triggers."),
    element("h3", null, `Drift Warnings (${report.drift_warnings.length})`),
    report.drift_warnings.length
      ? report.drift_warnings.map((d) =>
          element(
            "article",
            { class: "card" },
            element("h3", null, entryLink(d.entity_id, d.entity_title || d.entity_id)),
            element("div", { class: "meta" }, badge(`${d.silence_days} days silent`, "warning"), element("span", null, `last activity ${formatTimestamp(d.last_activity_at)}`)),
          ),
        )
      : emptyState("No drift warnings."),
    element("h3", null, `Stale Entries (${report.stale_entries.length})`),
    report.stale_entries.length
      ? report.stale_entries.map((s) =>
          element(
            "article",
            { class: "card" },
            element("h3", null, entryLink(s.entry_id, s.title || s.entry_id)),
            element("div", { class: "meta" }, badge(s.entry_type, "accent"), badge(`stale since ${s.stale_after}`, "warning")),
          ),
        )
      : emptyState("No stale entries."),
  );
}

// ---------------------------------------------------------------------------
// Ask View

function citationLink(citation) {
  if (citation.kind === "entry") {
    return element("a", { class: "badge accent", href: entryHref(citation.id) }, `${citation.title || citation.id} (${citation.entry_type})`);
  }
  if (citation.kind === "row") {
    return element(
      "a",
      { class: "badge", href: `#/tables/${encodeURIComponent(citation.table)}` },
      `${citation.table}:${citation.id}${citation.label ? ` (${citation.label})` : ""}`,
    );
  }
  return badge(JSON.stringify(citation));
}

function askView() {
  const questionInput = element("textarea", {
    placeholder: "Ask across your tables, entity dossiers, briefings, and notes…",
    required: true,
    autofocus: true,
  });
  const asOfInput = element("input", { type: "date" });
  const rawFallback = checkbox("Allow deterministic raw fallback if no allow_sensitive model is configured", false);
  const sensitiveQuery = checkbox("Treat question as sensitive (routes Plan and Ask to allow_sensitive models)", false);
  const submit = element("button", { type: "submit", class: "primary" }, "Ask");
  const resultArea = element("div");

  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, resultArea, async () => {
          resultArea.replaceChildren(spinnerNotice("Planning retrieval and synthesizing…"));
          const body = {
            question: questionInput.value.trim(),
            allow_raw_fallback: rawFallback.input.checked,
            sensitive: sensitiveQuery.input.checked,
          };
          if (asOfInput.value) {
            body.as_of = asOfInput.value;
          }
          const res = await api("POST", "/v1/ask", body);
          resultArea.replaceChildren(
            element(
              "section",
              { class: "card stack" },
              element(
                "div",
                { class: "meta" },
                res.sensitive_data_touched ? badge("sensitive data touched (allow_sensitive route)", "warning") : badge("standard route", "success"),
                element("span", null, `${res.retrieval_summary.table_queries_run} table query(s), ${res.retrieval_summary.dossiers_loaded} dossier(s), ${res.retrieval_summary.search_hits_returned} search hit(s)`),
              ),
              res.answer
                ? renderMarkdown(res.answer)
                : notice("warning", res.synthesis_skipped_reason || "Synthesis skipped; showing raw retrieved data."),
              res.citations && res.citations.length
                ? element("div", null, element("strong", null, "Citations"), element("div", { class: "citation-list" }, res.citations.map(citationLink)))
                : null,
              !res.answer && res.raw_results
                ? element("pre", null, element("code", null, JSON.stringify(res.raw_results, null, 2)))
                : null,
            ),
          );
        });
      },
    },
    labelled("Question", questionInput),
    element("div", { class: "row" }, labelled("As of date (optional)", asOfInput), rawFallback.label),
    sensitiveQuery.label,
    element("div", { class: "actions" }, submit),
  );

  return element(
    "div",
    null,
    viewHeader("Ask", "Natural-language Q&A backed by deterministic SQL, dossiers, and hybrid search."),
    form,
    resultArea,
  );
}

VIEWS.tables = tablesView;
VIEWS.changesets = changesetsView;
VIEWS.briefing = briefingView;
VIEWS.ask = askView;
