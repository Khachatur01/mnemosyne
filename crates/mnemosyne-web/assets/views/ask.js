// View 2: Ask — Unified Ask (Q&A with clickable citations & retrieval proof),
// Analyze (3 guided presets), and Chat (multi-turn tool-calling assistant).

import {
  MAX_CONVERSATION_TURNS,
  api,
  badge,
  busy,
  checkbox,
  currentRoute,
  daysAgoIso,
  details,
  el,
  emptyState,
  entityPicker,
  entryHref,
  errorNotice,
  labelled,
  localToday,
  navigate,
  notice,
  renderMarkdown,
  select,
  setChildren,
  spinnerNotice,
  state,
  svgIcon,
  viewHeader,
} from "../core.js";

function citationChip(citation) {
  if (citation.kind === "entry") {
    return el(
      "a",
      { class: "citation-chip", href: entryHref(citation.id) },
      `${citation.title || citation.id} (${citation.entry_type})`,
    );
  }
  if (citation.kind === "row") {
    return el(
      "a",
      {
        class: "citation-chip row-cite",
        href: `#/tables/${encodeURIComponent(citation.table)}?highlight=${encodeURIComponent(citation.id)}`,
      },
      `${citation.table}: ${citation.label || citation.id}`,
    );
  }
  return badge(JSON.stringify(citation));
}

function renderSourcesDrawer(res) {
  const raw = res.raw_results || {};
  const blocks = [];

  if (raw.table_results && raw.table_results.length) {
    for (const tr of raw.table_results) {
      const cols = tr.result.columns || [];
      const rows = tr.result.rows || [];
      blocks.push(
        el(
          "div",
          { class: "stack-sm" },
          el("strong", null, `Table query: ${tr.spec.from} (${rows.length} row${rows.length === 1 ? "" : "s"})`),
          rows.length
            ? el(
                "div",
                { class: "table-wrap" },
                el(
                  "table",
                  { class: "data-table" },
                  el("thead", null, el("tr", null, cols.map((c) => el("th", null, c.name)))),
                  el(
                    "tbody",
                    null,
                    rows.slice(0, 50).map((r) =>
                      el(
                        "tr",
                        null,
                        cols.map((c) => {
                          const v = r[c.name];
                          return el("td", null, v === null || v === undefined ? "—" : typeof v === "object" ? JSON.stringify(v) : String(v));
                        }),
                      ),
                    ),
                  ),
                ),
              )
            : el("span", { class: "hint" }, "No rows returned."),
        ),
      );
    }
  }

  if (raw.dossiers && raw.dossiers.length) {
    blocks.push(
      el(
        "div",
        { class: "stack-sm" },
        el("strong", null, `Dossiers loaded (${raw.dossiers.length})`),
        el(
          "ul",
          { class: "op-list" },
          raw.dossiers.map((d) =>
            el(
              "li",
              { class: "op-item" },
              el("a", { href: entryHref(d.entry.entry_id) }, d.entry.title),
              badge(d.entry.entry_type, "accent"),
              el("span", { class: "hint" }, `${d.table_slices.length} table slice(s), ${d.backlinked_notes.length} note(s)`),
            ),
          ),
        ),
      ),
    );
  }

  if (raw.searches && raw.searches.length) {
    const flatHits = raw.searches.flat();
    if (flatHits.length) {
      blocks.push(
        el(
          "div",
          { class: "stack-sm" },
          el("strong", null, `Search hits (${flatHits.length})`),
          el(
            "ul",
            { class: "op-list" },
            flatHits.map((h) =>
              el(
                "li",
                { class: "op-item" },
                el("a", { href: entryHref(h.entry_id) }, h.title),
                badge(h.entry_type, "accent"),
              ),
            ),
          ),
        ),
      );
    }
  }

  if (raw.entries && raw.entries.length) {
    blocks.push(
      el(
        "div",
        { class: "stack-sm" },
        el("strong", null, `Entries loaded (${raw.entries.length})`),
        el(
          "ul",
          { class: "op-list" },
          raw.entries.map((e) => el("li", { class: "op-item" }, el("a", { href: entryHref(e.entry_id) }, e.title), badge(e.entry_type, "accent"))),
        ),
      ),
    );
  }

  if (!blocks.length) {
    return null;
  }
  return details("Sources & Data Used", false, ...blocks);
}

function renderAnalysisResult(res) {
  const sum = res.retrieval_summary || {};
  const extra = (res.raw_results && res.raw_results.extra) || {};

  // Structured variance table for budget_vs_actual if present
  let varianceCard = null;
  if (Array.isArray(extra.budget_vs_actual) && extra.budget_vs_actual.length) {
    varianceCard = details(
      `Budget vs Actual Table (${extra.budget_vs_actual.length} group${extra.budget_vs_actual.length === 1 ? "" : "s"})`,
      true,
      el(
        "div",
        { class: "table-wrap" },
        el(
          "table",
          { class: "data-table" },
          el(
            "thead",
            null,
            el("tr", null, el("th", null, "Group"), el("th", { class: "num" }, "Budgeted"), el("th", { class: "num" }, "Actual"), el("th", { class: "num" }, "Variance"), el("th", null, "Status")),
          ),
          el(
            "tbody",
            null,
            extra.budget_vs_actual.map((row) =>
              el(
                "tr",
                null,
                el("td", null, String(row.group)),
                el("td", { class: "num" }, Number(row.budgeted).toLocaleString(undefined, { maximumFractionDigits: 2 })),
                el("td", { class: "num" }, Number(row.actual).toLocaleString(undefined, { maximumFractionDigits: 2 })),
                el("td", { class: "num" }, Number(row.variance).toLocaleString(undefined, { maximumFractionDigits: 2 })),
                el("td", null, row.over_budget ? badge("Over budget", "danger") : badge("Within budget", "success")),
              ),
            ),
          ),
        ),
      ),
    );
  }

  return el(
    "section",
    { class: "card stack" },
    el(
      "div",
      { class: "meta" },
      res.sensitive_data_touched ? badge("Sensitive route", "sensitive", "lock") : badge("Standard route", "success"),
      el(
        "span",
        null,
        `${sum.table_queries_run || 0} SQL query(s) · ${sum.dossiers_loaded || 0} dossier(s) · ${sum.search_hits_returned || 0} search hit(s)`,
      ),
    ),
    res.answer
      ? renderMarkdown(res.answer, [], res.citations || [])
      : notice("warning", res.synthesis_skipped_reason || "Synthesis skipped; showing deterministic retrieved data."),
    varianceCard,
    res.citations && res.citations.length
      ? el("div", null, el("span", { class: "hint" }, "Citations"), el("div", { class: "citation-list" }, res.citations.map(citationChip)))
      : null,
    renderSourcesDrawer(res),
  );
}

// ---------------------------------------------------------------------------
// Mode 1: Ask

function askMode() {
  const questionInput = el("textarea", {
    placeholder: "Ask across your tables, entity dossiers, briefings, and notes…\ne.g. “How much did I spend on kitchen wiring?” or “Brief me on Aram before our 1:1”",
    required: true,
    autofocus: true,
  });

  let sensitive = false;
  const sensitiveBtn = el(
    "button",
    {
      type: "button",
      class: "pill sensitive-toggle",
      "aria-pressed": "false",
      onclick: () => {
        sensitive = !sensitive;
        sensitiveBtn.setAttribute("aria-pressed", String(sensitive));
      },
    },
    svgIcon("lock", 13),
    "Sensitive",
  );
  const rawFallback = checkbox("Allow raw data if no sensitive model is configured", false);
  const asOfInput = el("input", { type: "date" });
  const submitBtn = el("button", { type: "submit", class: "primary" }, "Ask");
  const resultHost = el("div");

  const runAsk = () =>
    busy(submitBtn, resultHost, async () => {
      setChildren(resultHost, spinnerNotice("Planning deterministic retrieval and synthesizing…"));
      const body = {
        question: questionInput.value.trim(),
        allow_raw_fallback: rawFallback.input.checked,
        sensitive,
      };
      if (asOfInput.value) body.as_of = asOfInput.value;
      const res = await api("POST", "/v1/ask", body);
      setChildren(resultHost, renderAnalysisResult(res));
    });

  questionInput.addEventListener("keydown", (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter" && questionInput.value.trim()) {
      event.preventDefault();
      runAsk();
    }
  });

  const form = el(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        runAsk();
      },
    },
    questionInput,
    el(
      "div",
      { class: "row-inline between" },
      el("div", { class: "actions" }, sensitiveBtn),
      submitBtn,
    ),
    details(
      "Options",
      false,
      el("div", { class: "row" }, labelled("As of date (optional)", asOfInput), el("div", { class: "self-end" }, rawFallback.label)),
    ),
  );

  return el("div", { class: "stack" }, form, resultHost);
}

// ---------------------------------------------------------------------------
// Mode 2: Analyze (3 Presets)

async function analyzeMode() {
  let tables = [];
  try {
    const res = await api("GET", "/v1/tables");
    tables = res.tables || [];
  } catch {
    tables = [];
  }

  let activePreset = "entity_dossier_brief";
  const formHost = el("div");
  const resultHost = el("div");

  const presets = [
    ["entity_dossier_brief", "Entity Brief (1:1 Prep)", "Full dossier, field history, open context triggers, and recent notes."],
    ["budget_vs_actual", "Budget vs Actual", "Compare actual spending against a budget table grouped by category."],
    ["self_patterns", "Self-Patterns", "Trigger completion rates, reflections, and activity logs across a date range."],
  ];

  const renderPresetForm = () => {
    if (activePreset === "entity_dossier_brief") {
      const picker = entityPicker("", { required: true });
      const rawFallback = checkbox("Allow raw data fallback if no sensitive model", false);
      const submit = el("button", { type: "submit", class: "primary" }, "Run Brief");
      setChildren(
        formHost,
        el(
          "form",
          {
            class: "card stack",
            onsubmit: (event) => {
              event.preventDefault();
              busy(submit, resultHost, async () => {
                setChildren(resultHost, spinnerNotice("Gathering entity dossier & briefing…"));
                const res = await api("POST", "/v1/analyze", {
                  preset: "entity_dossier_brief",
                  entity_id: picker.input.value.trim(),
                  allow_raw_fallback: rawFallback.input.checked,
                });
                setChildren(resultHost, renderAnalysisResult(res));
              });
            },
          },
          labelled("Entity", picker.element),
          rawFallback.label,
          el("div", { class: "actions" }, submit),
        ),
      );
      return;
    }

    if (activePreset === "budget_vs_actual") {
      if (!tables.length) {
        setChildren(formHost, emptyState("No relational tables found", "Create a payments table and a budget table in Tables first."));
        return;
      }
      const tableOptions = tables.map((t) => [t.slug, `${t.title} (${t.slug})`]);
      const paymentsSel = select(tableOptions, tables[0].slug);
      const budgetSel = select(tableOptions, tables[Math.min(1, tables.length - 1)].slug);
      const groupBySel = el("select", { required: true });
      const amountSel = el("select", { required: true });
      const budgetColSel = el("select", { required: true });

      const syncColumns = () => {
        const pSchema = tables.find((t) => t.slug === paymentsSel.value);
        const bSchema = tables.find((t) => t.slug === budgetSel.value);
        const pCols = pSchema ? pSchema.columns.filter((c) => !c.deprecated) : [];
        const bCols = bSchema ? bSchema.columns.filter((c) => !c.deprecated) : [];
        const isNum = (c) => c.column_type && ["integer", "decimal", "money"].includes(c.column_type.kind);

        const pNum = pCols.filter(isNum);
        const bNum = bCols.filter(isNum);
        setChildren(groupBySel, bCols.map((c) => el("option", { value: c.name }, c.name)));
        setChildren(amountSel, (pNum.length ? pNum : pCols).map((c) => el("option", { value: c.name }, c.name)));
        setChildren(budgetColSel, (bNum.length ? bNum : bCols).map((c) => el("option", { value: c.name }, c.name)));
      };
      paymentsSel.addEventListener("change", syncColumns);
      budgetSel.addEventListener("change", syncColumns);
      syncColumns();

      const fromDate = el("input", { type: "date" });
      const toDate = el("input", { type: "date" });
      const rawFallback = checkbox("Allow raw data fallback if no sensitive model", false);
      const submit = el("button", { type: "submit", class: "primary" }, "Analyze Variance");

      setChildren(
        formHost,
        el(
          "form",
          {
            class: "card stack",
            onsubmit: (event) => {
              event.preventDefault();
              busy(submit, resultHost, async () => {
                setChildren(resultHost, spinnerNotice("Running SQL aggregations and analyzing variance…"));
                const body = {
                  preset: "budget_vs_actual",
                  payments_table: paymentsSel.value,
                  budget_table: budgetSel.value,
                  group_by_column: groupBySel.value,
                  amount_column: amountSel.value,
                  budget_column: budgetColSel.value,
                  allow_raw_fallback: rawFallback.input.checked,
                };
                if (fromDate.value) body.from_date = fromDate.value;
                if (toDate.value) body.to_date = toDate.value;
                const res = await api("POST", "/v1/analyze", body);
                setChildren(resultHost, renderAnalysisResult(res));
              });
            },
          },
          el("div", { class: "row" }, labelled("Payments table", paymentsSel), labelled("Budget table", budgetSel)),
          el("div", { class: "row" }, labelled("Group by column (on budget)", groupBySel), labelled("Amount column (on payments)", amountSel), labelled("Budget column", budgetColSel)),
          el("div", { class: "row" }, labelled("From date (optional)", fromDate), labelled("To date (optional)", toDate)),
          rawFallback.label,
          el("div", { class: "actions" }, submit),
        ),
      );
      return;
    }

    // self_patterns
    const fromDate = el("input", { type: "date", value: daysAgoIso(30), required: true });
    const toDate = el("input", { type: "date", value: localToday(), required: true });
    const tableBoxes = tables.map((t) => ({ slug: t.slug, ...checkbox(`${t.title} (${t.slug})`, false) }));
    const rawFallback = checkbox("Allow raw data fallback if no sensitive model", false);
    const submit = el("button", { type: "submit", class: "primary" }, "Analyze Patterns");

    setChildren(
      formHost,
      el(
        "form",
        {
          class: "card stack",
          onsubmit: (event) => {
            event.preventDefault();
            busy(submit, resultHost, async () => {
              setChildren(resultHost, spinnerNotice("Analyzing patterns and trigger history…"));
              const include_tables = tableBoxes.filter((b) => b.input.checked).map((b) => b.slug);
              const body = {
                preset: "self_patterns",
                from_date: fromDate.value,
                to_date: toDate.value,
                allow_raw_fallback: rawFallback.input.checked,
              };
              if (include_tables.length) body.include_tables = include_tables;
              const res = await api("POST", "/v1/analyze", body);
              setChildren(resultHost, renderAnalysisResult(res));
            });
          },
        },
        el("div", { class: "row" }, labelled("From date", fromDate), labelled("To date", toDate)),
        tables.length
          ? el("div", { class: "stack-sm" }, el("strong", { class: "label-sm" }, "Include log tables (optional)"), el("div", { class: "pill-bar" }, tableBoxes.map((b) => b.label)))
          : null,
        rawFallback.label,
        el("div", { class: "actions" }, submit),
      ),
    );
  };

  const presetBtns = presets.map(([id, title, desc]) => {
    const btn = el(
      "button",
      {
        type: "button",
        class: "preset-card",
        "aria-pressed": String(id === activePreset),
        onclick: () => {
          activePreset = id;
          for (const b of presetBtns) b.setAttribute("aria-pressed", String(b === btn));
          setChildren(resultHost);
          renderPresetForm();
        },
      },
      el("strong", null, title),
      el("span", null, desc),
    );
    return btn;
  });

  renderPresetForm();
  return el("div", { class: "stack" }, el("div", { class: "preset-grid" }, presetBtns), formHost, resultHost);
}

// ---------------------------------------------------------------------------
// Mode 3: Chat (Assistant)

function conversationMessages(turns) {
  const messages = turns
    .filter((t) => t.text.trim())
    .map((t) => ({ role: t.role, text: t.text }))
    .slice(-MAX_CONVERSATION_TURNS);
  while (messages.length && messages[0].role !== "user") {
    messages.shift();
  }
  return messages;
}

function chatMode() {
  const conv = state.conversation;
  const list = el("div", { class: "conversation", "aria-live": "polite" });
  const input = el("textarea", {
    placeholder: "Ask a follow-up, search your knowledge, or tell the assistant to create a note or reminder…",
    value: conv.draft,
    autofocus: true,
  });
  const sendBtn = el("button", { type: "submit", class: "primary" }, "Send");
  const newChatBtn = el("button", { type: "button", class: "small" }, "New Chat");
  const messageArea = el("div");

  const paint = () => {
    setChildren(
      list,
      conv.turns.length || conv.pending
        ? conv.turns.map((turn) => {
            const isOwner = turn.role === "user";
            const toolsNode =
              !isOwner && turn.actions && turn.actions.length
                ? details(
                    `Used ${turn.actions.length} tool${turn.actions.length === 1 ? "" : "s"}`,
                    false,
                    el(
                      "div",
                      { class: "pill-bar" },
                      turn.actions.map((a) =>
                        badge(a.ok ? a.tool : `${a.tool} (failed)`, a.ok ? "accent" : "danger"),
                      ),
                    ),
                  )
                : null;
            return el(
              "div",
              { class: isOwner ? "turn owner" : "turn assistant" },
              el("div", { class: "turn-who" }, isOwner ? "You" : "Assistant"),
              el("div", { class: "turn-text" }, turn.text),
              toolsNode,
            );
          })
        : emptyState("Start a conversation", "The assistant can search entries, inspect dossiers, query tables, and manage triggers."),
      conv.pending ? spinnerNotice("Thinking…") : null,
    );
    sendBtn.disabled = conv.pending || !input.value.trim();
    newChatBtn.disabled = !conv.turns.length && !conv.pending;
    setChildren(messageArea, conv.error ? errorNotice(conv.error) : null);
  };
  conv.view = { paint, input };

  const submit = async () => {
    const text = input.value.trim();
    if (!text || conv.pending) return;
    const generation = conv.generation;
    const ownerTurn = { role: "user", text };
    conv.pending = true;
    conv.error = null;
    paint();
    try {
      const response = await api("POST", "/v1/converse", {
        messages: conversationMessages([...conv.turns, ownerTurn]),
      });
      if (generation === conv.generation) {
        conv.turns.push(ownerTurn, { role: "assistant", text: response.reply, actions: response.actions });
        conv.draft = "";
        conv.view.input.value = "";
      }
    } catch (error) {
      if (generation === conv.generation) {
        conv.error = error;
      }
    } finally {
      if (generation === conv.generation) {
        conv.pending = false;
        conv.view.paint();
      }
    }
  };

  input.addEventListener("input", () => {
    conv.draft = input.value;
    sendBtn.disabled = conv.pending || !input.value.trim();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      submit();
    }
  });
  newChatBtn.addEventListener("click", () => {
    conv.generation += 1;
    conv.turns = [];
    conv.pending = false;
    conv.error = null;
    paint();
    input.focus();
  });

  const form = el(
    "form",
    {
      class: "card stack-sm",
      onsubmit: (event) => {
        event.preventDefault();
        submit();
      },
    },
    input,
    el(
      "div",
      { class: "row-inline between" },
      el("span", { class: "hint" }, "Enter to send · Shift+Enter for new line"),
      el("div", { class: "actions" }, newChatBtn, sendBtn),
    ),
  );
  paint();
  return el("div", { class: "stack" }, list, messageArea, form);
}

// ---------------------------------------------------------------------------
// Ask View Entry Point

export async function askView(route) {
  const modeParam = route.query.get("mode");
  const mode = modeParam === "analyze" || modeParam === "chat" ? modeParam : "ask";

  const modeSwitch = el(
    "div",
    { class: "segmented", role: "tablist", "aria-label": "Ask modes" },
    [
      ["ask", "Ask"],
      ["analyze", "Analyze"],
      ["chat", "Chat"],
    ].map(([m, label]) =>
      el(
        "button",
        {
          type: "button",
          role: "tab",
          "aria-pressed": String(mode === m),
          onclick: () => navigate(m === "ask" ? "#/ask" : `#/ask?mode=${m}`),
        },
        label,
      ),
    ),
  );

  let body;
  if (mode === "analyze") {
    body = await analyzeMode();
  } else if (mode === "chat") {
    body = chatMode();
  } else {
    body = askMode();
  }

  return el(
    "div",
    { class: "stack" },
    viewHeader("Ask", "Natural-language Q&A, structured analysis presets, and interactive assistant.", modeSwitch),
    body,
  );
}
