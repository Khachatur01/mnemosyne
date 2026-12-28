// View 1: Today — Quick Capture Hero, Open ChangeSets (auto-hidden when empty),
// Attention & Briefing (Today / This Week / By Context), and Guided Trigger Modal.

import {
  MAX_FILE_BYTES,
  api,
  apiUpload,
  badge,
  browserTimeZone,
  busy,
  checkbox,
  confirmDialog,
  describeError,
  details,
  el,
  emptyState,
  entityPicker,
  entryLink,
  entryTypeSelect,
  entryTypes,
  errorNotice,
  formatFileSize,
  formatTimestamp,
  isAudioFile,
  labelled,
  localToday,
  notice,
  openModal,
  relativeDay,
  resolveEntityTitles,
  cachedEntityTitle,
  select,
  setChildren,
  spinnerNotice,
  state,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";

const CHANGESET_TONES = {
  needs_clarification: "warning",
  pending_review: "accent",
  applied: "success",
  reverted: "",
  rejected: "danger",
};

function describeOp(op) {
  switch (op.op) {
    case "create_entity":
      return { tag: `+ ${op.entry_type}`, text: op.title };
    case "update_entity":
      return { tag: "~ entity", text: `Update ${cachedEntityTitle(op.target) || op.target}` };
    case "create_note":
      return { tag: `+ ${op.entry_type}`, text: op.title };
    case "insert_row": {
      const preview = Object.entries(op.cells || {})
        .slice(0, 3)
        .map(([k, v]) => `${k}: ${typeof v === "object" && v !== null ? JSON.stringify(v) : v}`)
        .join(" · ");
      return { tag: `+ row in ${op.table}`, text: preview || "(empty)" };
    }
    case "update_row":
      return { tag: `~ row in ${op.table}`, text: String(op.row_id || "") };
    case "create_trigger":
      return { tag: "+ trigger", text: op.title };
    default:
      return { tag: op.op || "op", text: JSON.stringify(op) };
  }
}

function renderClarificationSection(cs, openQuestions, onUpdated) {
  const msg = el("div");
  const singleQuestion = openQuestions.length === 1;
  const answers = new Map();

  const submitAnswers = async (btn, explicitAnswers) => {
    const list = explicitAnswers || [...answers.entries()].map(([question_id, answer]) => ({ question_id, answer }));
    if (!list.length) return;
    await busy(btn, msg, async () => {
      const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/resolve`, { answers: list });
      toast("success", updated.status === "applied" ? "Resolved and applied." : "Clarification resolved.");
      await onUpdated(updated);
    });
  };

  const blocks = openQuestions.map((q) => {
    const kind = q.kind || {};
    if (kind.kind === "ambiguous_entity") {
      const btnRow = el("div", { class: "actions" });
      const selectChoice = (choiceBtn, answer) => {
        if (singleQuestion) {
          submitAnswers(choiceBtn, [{ question_id: q.question_id, answer }]);
        } else {
          answers.set(q.question_id, answer);
          for (const b of btnRow.querySelectorAll("button")) {
            b.classList.remove("primary");
          }
          choiceBtn.classList.add("primary");
        }
      };

      for (const cand of kind.candidates || []) {
        const label = cand.detail ? `${cand.label} (${cand.detail})` : cand.label;
        const btn = el("button", { type: "button", class: "small" }, label);
        btn.addEventListener("click", () => selectChoice(btn, { kind: "select_entity", entry_id: cand.entry_id }));
        btnRow.append(btn);
      }
      const createBtn = el("button", { type: "button", class: "small" }, `Create new “${kind.mention}”`);
      createBtn.addEventListener("click", () => selectChoice(createBtn, { kind: "create_new_entity" }));
      const skipBtn = el("button", { type: "button", class: "small" }, "Skip");
      skipBtn.addEventListener("click", () => selectChoice(skipBtn, { kind: "skip_operation" }));
      btnRow.append(createBtn, skipBtn);

      return el("div", { class: "clarify-box stack-sm" }, el("strong", null, q.prompt), btnRow);
    }

    if (kind.kind === "confirm_new_entity") {
      const types = entryTypes();
      const firstIdentifiable = types.find((t) => t.identifiable);
      const defaultType =
        kind.proposed_type ||
        (firstIdentifiable && firstIdentifiable.name) ||
        (types.some((t) => t.name === "concept") ? "concept" : types[0] && types[0].name) ||
        "concept";
      const typeSelect = entryTypeSelect(defaultType, null, {
        "aria-label": `Entry type for ${kind.mention}`,
      });
      if (!typeSelect.options.length) {
        typeSelect.append(el("option", { value: defaultType, selected: true }, defaultType));
      }
      const btnRow = el("div", { class: "actions" });
      const createBtn = el("button", { type: "button", class: "small primary" }, `Create “${kind.mention}”`);
      const skipBtn = el("button", { type: "button", class: "small" }, "Skip");
      const pick = (btn, answer) => {
        if (singleQuestion) {
          submitAnswers(btn, [{ question_id: q.question_id, answer }]);
        } else {
          answers.set(q.question_id, answer);
          createBtn.classList.toggle("primary", btn === createBtn);
          skipBtn.classList.toggle("primary", btn === skipBtn);
        }
      };
      typeSelect.addEventListener("change", () => {
        const current = answers.get(q.question_id);
        if (current && current.kind === "create_new_entity") {
          answers.set(q.question_id, {
            kind: "create_new_entity",
            entry_type: typeSelect.value,
            title: kind.mention,
          });
        }
      });
      createBtn.addEventListener("click", () =>
        pick(createBtn, {
          kind: "create_new_entity",
          entry_type: typeSelect.value,
          title: kind.mention,
        }),
      );
      skipBtn.addEventListener("click", () => pick(skipBtn, { kind: "skip_operation" }));
      btnRow.append(typeSelect, createBtn, skipBtn);
      return el("div", { class: "clarify-box stack-sm" }, el("strong", null, q.prompt), btnRow);
    }

    // missing_field
    const input = el("input", { type: "text", placeholder: `Enter ${kind.field || "value"}…` });
    const parseVal = () => {
      const raw = input.value.trim();
      if (!raw) return null;
      try {
        return JSON.parse(raw);
      } catch {
        return raw;
      }
    };
    input.addEventListener("input", () => {
      const val = parseVal();
      if (val !== null) {
        answers.set(q.question_id, { kind: "provide_field", value: val });
      } else {
        answers.delete(q.question_id);
      }
    });
    const sendBtn = singleQuestion
      ? el(
          "button",
          {
            type: "button",
            class: "small primary",
            onclick: () => {
              const val = parseVal();
              if (val === null) return;
              submitAnswers(sendBtn, [{ question_id: q.question_id, answer: { kind: "provide_field", value: val } }]);
            },
          },
          "Submit Answer",
        )
      : null;

    return el(
      "div",
      { class: "clarify-box stack-sm" },
      el("strong", null, q.prompt),
      el("div", { class: "row-inline" }, el("div", { class: "grow" }, input), sendBtn),
    );
  });

  const batchBtn = !singleQuestion
    ? el(
        "button",
        {
          type: "button",
          class: "small primary",
          onclick: () => submitAnswers(batchBtn),
        },
        "Submit Answers",
      )
    : null;

  return el("div", { class: "stack-sm" }, ...blocks, batchBtn ? el("div", { class: "actions" }, batchBtn) : null, msg);
}

export function renderChangeSetCard(cs, onUpdated) {
  const msg = el("div");
  const openQuestions = (cs.clarifications || []).filter((q) => !q.answer);
  const ops = (cs.operations || []).map((op) => {
    const d = describeOp(op);
    return el("li", { class: "op-item" }, badge(d.tag, "accent"), el("span", null, d.text));
  });

  const actions = [];
  if (cs.status === "pending_review") {
    const confirmBtn = el("button", { type: "button", class: "small primary" }, "Confirm");
    confirmBtn.addEventListener("click", () =>
      busy(confirmBtn, msg, async () => {
        const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/commit`, {});
        toast("success", "ChangeSet applied.");
        await onUpdated(updated);
      }),
    );
    const discardBtn = el("button", { type: "button", class: "small danger" }, "Discard");
    discardBtn.addEventListener("click", () =>
      busy(discardBtn, msg, async () => {
        const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/reject`, {});
        toast("success", "ChangeSet discarded.");
        await onUpdated(updated);
      }),
    );
    actions.push(confirmBtn, discardBtn);
  } else if (cs.status === "needs_clarification") {
    const discardBtn = el("button", { type: "button", class: "small danger" }, "Discard");
    discardBtn.addEventListener("click", () =>
      busy(discardBtn, msg, async () => {
        const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/reject`, {});
        toast("success", "ChangeSet discarded.");
        await onUpdated(updated);
      }),
    );
    actions.push(discardBtn);
  } else if (cs.status === "applied") {
    const undoBtn = el("button", { type: "button", class: "small danger" }, "Undo");
    undoBtn.addEventListener("click", () =>
      busy(undoBtn, msg, async () => {
        const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/revert`, {});
        toast("success", "ChangeSet undone.");
        await onUpdated(updated);
      }),
    );
    actions.push(undoBtn);
  }

  return el(
    "article",
    { class: "card stack-sm" },
    el(
      "div",
      { class: "row-inline between" },
      el("strong", null, cs.summary || cs.id),
      badge(cs.status.replaceAll("_", " "), CHANGESET_TONES[cs.status] || ""),
    ),
    el(
      "div",
      { class: "meta" },
      el("span", null, `${cs.source_kind}: ${cs.source_reference}`),
      el("span", null, formatTimestamp(cs.created_at)),
    ),
    ops.length ? el("ul", { class: "op-list" }, ops) : null,
    openQuestions.length ? renderClarificationSection(cs, openQuestions, onUpdated) : null,
    actions.length ? el("div", { class: "actions" }, actions) : null,
    msg,
  );
}

// ---------------------------------------------------------------------------
// Quick Capture Hero Card

function quickCaptureCard(onCaptured) {
  const textarea = el("textarea", {
    class: "capture-textarea",
    placeholder: "Drop a thought, payment, decision, reminder, or drop a file/receipt…",
    "aria-label": "Quick capture",
  });
  const autoResize = () => {
    textarea.style.height = "auto";
    textarea.style.height = `${Math.max(72, Math.min(240, textarea.scrollHeight))}px`;
  };
  textarea.addEventListener("input", autoResize);

  let sensitive = false;
  const sensitiveBtn = el(
    "button",
    {
      type: "button",
      class: "pill sensitive-toggle",
      "aria-pressed": "false",
      title: "Route only to providers with allow_sensitive enabled",
      onclick: () => {
        sensitive = !sensitive;
        sensitiveBtn.setAttribute("aria-pressed", String(sensitive));
      },
    },
    svgIcon("lock", 13),
    "Sensitive",
  );

  // Attached binary refs (images/files) and pending files
  const attachedRefs = []; // { name, ref }
  const chipsHost = el("div", { class: "capture-chips", hidden: true });
  const renderChips = () => {
    chipsHost.hidden = attachedRefs.length === 0;
    setChildren(
      chipsHost,
      attachedRefs.map((item, idx) =>
        el(
          "span",
          { class: "chip" },
          svgIcon("paperclip", 12),
          item.name,
          el(
            "button",
            {
              type: "button",
              "aria-label": `Remove ${item.name}`,
              onclick: () => {
                attachedRefs.splice(idx, 1);
                renderChips();
              },
            },
            "×",
          ),
        ),
      ),
    );
  };

  const statusArea = el("div");
  const inlineResultArea = el("div");
  const fileInput = el("input", { type: "file", multiple: true, hidden: true });

  const handleFiles = async (files) => {
    for (const file of files) {
      if (file.size > MAX_FILE_BYTES) {
        setChildren(statusArea, notice("warning", `${file.name} (${formatFileSize(file.size)}) exceeds the 25 MiB limit.`));
        continue;
      }
      if (isAudioFile(file)) {
        setChildren(statusArea, spinnerNotice(`Transcribing ${file.name}…`));
        try {
          const query = new URLSearchParams({ file_name: file.name });
          if (sensitive) query.set("sensitive", "true");
          const res = await apiUpload(`/v1/transcribe?${query}`, file);
          const prefix = textarea.value.trim() ? `${textarea.value.trim()}\n\n` : "";
          textarea.value = `${prefix}${res.text}`;
          autoResize();
          setChildren(statusArea, notice("success", `Transcribed ${file.name} via ${res.transcribed_by}. Review and press Capture.`));
        } catch (error) {
          setChildren(statusArea, errorNotice(error));
        }
        continue;
      }
      if (/\.(pdf|docx|txt|md|markdown|json)$/i.test(file.name)) {
        setChildren(statusArea, spinnerNotice(`Uploading ${file.name} for document extraction…`));
        try {
          const query = new URLSearchParams({
            file_name: file.name,
            source_kind: "web",
            source_reference: file.name,
          });
          if (sensitive) query.set("sensitive", "true");
          const res = await apiUpload(`/v1/capture/file?${query}`, file);
          setChildren(
            statusArea,
            notice(
              "success",
              `Queued ${file.name} (${res.read_as}) for background capture. `,
              el("a", { href: "#/jobs" }, "View jobs"),
            ),
          );
        } catch (error) {
          setChildren(statusArea, errorNotice(error));
        }
        continue;
      }

      // Generic binary / receipt image -> upload as content-addressed attachment
      setChildren(statusArea, spinnerNotice(`Attaching ${file.name}…`));
      try {
        const query = new URLSearchParams({ filename: file.name });
        const meta = await apiUpload(`/v1/attachments?${query}`, file);
        attachedRefs.push({ name: file.name, ref: meta.attachment_ref });
        renderChips();
        setChildren(statusArea);
      } catch (error) {
        setChildren(statusArea, errorNotice(error));
      }
    }
  };

  fileInput.addEventListener("change", () => {
    if (fileInput.files.length) {
      handleFiles([...fileInput.files]);
      fileInput.value = "";
    }
  });

  const attachBtn = el(
    "button",
    { type: "button", class: "small", onclick: () => fileInput.click() },
    svgIcon("paperclip", 14),
    "Attach file / audio",
  );
  const captureBtn = el("button", { type: "submit", class: "primary small" }, "Capture");

  const submitCapture = async () => {
    const content = textarea.value.trim();
    if (!content && !attachedRefs.length) {
      setChildren(statusArea, notice("warning", "Write a note or attach a file first."));
      return;
    }
    await busy(captureBtn, statusArea, async () => {
      const body = {
        source_kind: "web",
        source_reference: `web-${localToday()}`,
        format: "text",
        content: content || `Attached ${attachedRefs.map((a) => a.name).join(", ")}`,
        attachment_refs: attachedRefs.map((a) => a.ref),
        sensitive,
      };
      const cs = await api("POST", "/v1/capture", body);
      textarea.value = "";
      attachedRefs.length = 0;
      renderChips();
      autoResize();

      const paintInline = async (currentCs) => {
        if (!currentCs || currentCs.status === "rejected" || currentCs.status === "reverted") {
          setChildren(inlineResultArea);
          await onCaptured();
          return;
        }
        setChildren(inlineResultArea, renderChangeSetCard(currentCs, paintInline));
        await onCaptured();
      };
      setChildren(inlineResultArea, renderChangeSetCard(cs, paintInline));
      await onCaptured();
    });
  };

  textarea.addEventListener("keydown", (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      submitCapture();
    }
  });

  const card = el(
    "form",
    {
      class: "card capture-card",
      onsubmit: (event) => {
        event.preventDefault();
        submitCapture();
      },
      ondragover: (event) => {
        event.preventDefault();
        card.classList.add("dragover");
      },
      ondragleave: () => card.classList.remove("dragover"),
      ondrop: (event) => {
        event.preventDefault();
        card.classList.remove("dragover");
        if (event.dataTransfer && event.dataTransfer.files.length) {
          handleFiles([...event.dataTransfer.files]);
        }
      },
    },
    fileInput,
    textarea,
    chipsHost,
    el(
      "div",
      { class: "capture-toolbar" },
      el("div", { class: "capture-tools-left" }, attachBtn, sensitiveBtn, el("span", { class: "hint" }, "⌘/Ctrl + Enter")),
      el("div", { class: "capture-tools-right" }, captureBtn),
    ),
  );

  return el("div", { class: "stack-sm" }, card, statusArea, inlineResultArea);
}

// ---------------------------------------------------------------------------
// Guided + New Trigger Modal

async function openNewTriggerModal(onCreated, prefillEntityId = "") {
  let tables = [];
  try {
    const res = await api("GET", "/v1/tables");
    tables = res.tables || [];
  } catch {
    tables = [];
  }

  const titleInput = el("input", { type: "text", required: true, maxlength: 300, placeholder: "Follow up on contract" });
  const bodyInput = el("textarea", { placeholder: "Optional notes or checklist…" });
  const kindSelect = select(
    [
      ["once", "Once at a date & time"],
      ["deadline", "Deadline with lead days"],
      ["cron", "Repeating schedule (Cron)"],
      ["context", "Context reminder (when viewing entity)"],
      ["drift", "Drift nudge (if entity goes silent)"],
      ["data_date_relative", "Relative to a table row date"],
    ],
    prefillEntityId ? "context" : "once",
  );
  const deliverySelect = select(
    [
      ["push", "Push notification"],
      ["digest", "Digest batch"],
      ["pull_only", "Pull-only (briefings only)"],
    ],
    prefillEntityId ? "pull_only" : "push",
  );

  // Condition-specific fields
  const onceAt = el("input", { type: "datetime-local", required: true });
  const onceBox = el("div", { class: "stack-sm" }, labelled("Fire at", onceAt, "Your browser time zone."));

  const dueInput = el("input", { type: "date", min: localToday(), required: true });
  const leadInput = el("input", { type: "text", value: "7, 1", placeholder: "e.g. 14, 7, 1" });
  const deadlineBox = el("div", { class: "row" }, labelled("Due date", dueInput), labelled("Lead days (comma-separated)", leadInput));

  const cronExpr = el("input", { type: "text", value: "0 9 * * MON", placeholder: "0 9 * * MON", required: true });
  const cronTz = el("input", { type: "text", value: browserTimeZone(), required: true });
  const cronBox = el("div", { class: "row" }, labelled("Cron expression", cronExpr, "min hour dom month dow"), labelled("IANA Time zone", cronTz));

  const entityPick = entityPicker(prefillEntityId, { required: true });
  const contextKind = select(
    [
      ["person", "Person"],
      ["project", "Project"],
      ["place", "Place"],
      ["tag", "Tag"],
    ],
    "person",
  );
  const contextBox = el("div", { class: "row" }, labelled("Context kind", contextKind));

  const silenceDays = el("input", { type: "number", min: 1, max: 3650, value: "30", required: true });
  const driftBox = el("div", { class: "stack-sm" }, labelled("Warn after silence (days)", silenceDays));

  const entityWrap = labelled("Entity", entityPick.element);

  // DataDateRelative fields
  const tableSelect = select(
    tables.length ? tables.map((t) => [t.slug, `${t.title} (${t.slug})`]) : [["", "(no tables)"]],
    tables[0] ? tables[0].slug : "",
  );
  const dateColSelect = el("select");
  const rowIdInput = el("input", { type: "text", class: "path", placeholder: "row_…", required: true });
  const offsetDaysInput = el("input", { type: "number", value: "-7", required: true });
  const deliverLocalInput = el("input", { type: "time", value: "09:00", required: true });
  const syncDateCols = () => {
    const schema = tables.find((t) => t.slug === tableSelect.value);
    const cols = schema ? schema.columns.filter((c) => c.column_type && (c.column_type.kind === "date" || c.column_type.kind === "datetime")) : [];
    setChildren(
      dateColSelect,
      cols.length ? cols.map((c) => el("option", { value: c.name }, c.name)) : el("option", { value: "" }, "(no date columns)"),
    );
  };
  tableSelect.addEventListener("change", syncDateCols);
  syncDateCols();

  const dataDateBox = el(
    "div",
    { class: "stack-sm" },
    el("div", { class: "row" }, labelled("Table", tableSelect), labelled("Date column", dateColSelect)),
    el("div", { class: "row" }, labelled("Row ID", rowIdInput), labelled("Offset days", offsetDaysInput, "Negative = before date"), labelled("Deliver at", deliverLocalInput)),
  );

  const syncKind = () => {
    const k = kindSelect.value;
    onceBox.hidden = k !== "once";
    onceAt.required = k === "once";
    deadlineBox.hidden = k !== "deadline";
    dueInput.required = k === "deadline";
    cronBox.hidden = k !== "cron";
    cronExpr.required = k === "cron";
    contextBox.hidden = k !== "context";
    driftBox.hidden = k !== "drift";
    silenceDays.required = k === "drift";
    entityWrap.hidden = k !== "context" && k !== "drift";
    entityPick.input.required = k === "context" || k === "drift";
    dataDateBox.hidden = k !== "data_date_relative";
    rowIdInput.required = k === "data_date_relative";
    if (k === "context") {
      deliverySelect.value = "pull_only";
      deliverySelect.disabled = true;
    } else {
      deliverySelect.disabled = false;
    }
  };
  kindSelect.addEventListener("change", syncKind);
  syncKind();

  const msg = el("div");
  const submitBtn = el("button", { type: "submit", class: "primary" }, "Create Trigger");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submitBtn, msg, async () => {
          const k = kindSelect.value;
          let condition;
          let context_entity_id = null;
          if (k === "once") {
            const iso = new Date(onceAt.value).toISOString();
            condition = { kind: "once", at: iso };
          } else if (k === "deadline") {
            const lead_days = leadInput.value
              .split(",")
              .map((s) => Number.parseInt(s.trim(), 10))
              .filter((n) => Number.isInteger(n) && n >= 0);
            condition = { kind: "deadline", due: dueInput.value, lead_days };
          } else if (k === "cron") {
            condition = { kind: "cron", expr: cronExpr.value.trim(), timezone: cronTz.value.trim() || "UTC" };
          } else if (k === "context") {
            const eid = entityPick.input.value.trim();
            condition = { kind: "context", context_kind: contextKind.value, entity_id: eid };
            context_entity_id = eid;
          } else if (k === "drift") {
            const eid = entityPick.input.value.trim();
            condition = { kind: "drift", entity_id: eid, max_silence_days: Number(silenceDays.value), check_tables: [] };
            context_entity_id = eid;
          } else if (k === "data_date_relative") {
            condition = {
              kind: "data_date_relative",
              table: tableSelect.value,
              row_id: rowIdInput.value.trim(),
              date_column: dateColSelect.value,
              offset_days: Number(offsetDaysInput.value),
              deliver_at_local: `${deliverLocalInput.value}:00`,
              timezone: browserTimeZone(),
            };
          }

          const payload = {
            title: titleInput.value.trim(),
            condition,
            delivery_mode: deliverySelect.value,
          };
          if (bodyInput.value.trim()) payload.body = bodyInput.value.trim();
          if (context_entity_id) payload.context_entity_id = context_entity_id;

          await api("POST", "/v1/triggers", payload);
          modal.close();
          toast("success", "Trigger created.");
          await onCreated();
        });
      },
    },
    labelled("Title", titleInput),
    labelled("Details (optional)", bodyInput),
    el("div", { class: "row" }, labelled("Condition", kindSelect), labelled("Delivery", deliverySelect)),
    onceBox,
    deadlineBox,
    cronBox,
    entityWrap,
    contextBox,
    driftBox,
    dataDateBox,
    msg,
    el("div", { class: "actions end" }, submitBtn),
  );

  const modal = openModal({ title: "New Trigger", body: form });
}

// ---------------------------------------------------------------------------
// Trigger & Briefing Cards

function renderTriggerCard(trig, onUpdated) {
  const msg = el("div");
  const isTerminal = trig.state === "done" || trig.state === "dismissed";

  const runAction = (btn, action, body, label) =>
    busy(btn, msg, async () => {
      await api("POST", `/v1/triggers/${encodeURIComponent(trig.trigger_id)}/${action}`, body);
      toast("success", label);
      await onUpdated();
    });

  const doneBtn = el("button", { type: "button", class: "small primary" }, svgIcon("check", 13), "Done");
  doneBtn.addEventListener("click", () => runAction(doneBtn, "done", {}, "Marked done."));

  const snoozePopover = el("div", { class: "menu-popover", hidden: true });
  const snoozeOptions = [
    ["10m", "10 minutes"],
    ["1h", "1 hour"],
    ["1d", "Tomorrow (24h)"],
    ["1w", "Next week (7d)"],
  ];
  for (const [dur, label] of snoozeOptions) {
    const optBtn = el("button", { type: "button" }, label);
    optBtn.addEventListener("click", () => {
      snoozePopover.hidden = true;
      runAction(snoozeBtn, "snooze", { in: dur }, `Snoozed for ${label.toLowerCase()}.`);
    });
    snoozePopover.append(optBtn);
  }
  const snoozeBtn = el("button", { type: "button", class: "small" }, "Snooze ▾");
  snoozeBtn.addEventListener("click", (e) => {
    e.stopPropagation();
    snoozePopover.hidden = !snoozePopover.hidden;
  });
  document.addEventListener("click", () => {
    snoozePopover.hidden = true;
  });

  const dismissBtn = el("button", { type: "button", class: "small danger" }, "Dismiss");
  dismissBtn.addEventListener("click", async () => {
    if (await confirmDialog({ title: "Dismiss trigger?", message: `Dismiss “${trig.title}”?`, confirmLabel: "Dismiss" })) {
      runAction(dismissBtn, "dismiss", {}, "Trigger dismissed.");
    }
  });

  const entityId = trig.context_entity_id || (trig.linked_entities && trig.linked_entities[0]);
  const dueBadge = trig.condition && trig.condition.due ? relativeDay(trig.condition.due) : null;

  return el(
    "article",
    { class: "card stack-sm" },
    el(
      "div",
      { class: "row-inline between" },
      el("strong", null, trig.title),
      el(
        "div",
        { class: "row-inline" },
        dueBadge ? badge(dueBadge.text, dueBadge.tone) : null,
        badge((trig.condition && trig.condition.kind ? trig.condition.kind : "trigger").replaceAll("_", " "), "accent"),
      ),
    ),
    trig.body ? el("p", { class: "hint m-0" }, trig.body) : null,
    el(
      "div",
      { class: "meta" },
      badge(trig.delivery_mode.replaceAll("_", " ")),
      trig.next_eval_at ? el("span", null, `due ${formatTimestamp(trig.next_eval_at)}`) : null,
      entityId ? entryLink(entityId, cachedEntityTitle(entityId) || entityId) : null,
    ),
    msg,
    !isTerminal
      ? el(
          "div",
          { class: "actions" },
          doneBtn,
          el("div", { class: "menu-wrap" }, snoozeBtn, snoozePopover),
          dismissBtn,
        )
      : null,
  );
}

// ---------------------------------------------------------------------------
// Today View Entry Point

export async function todayView() {
  let scope = "today";
  let contextEntityId = "";

  const changesetsHost = el("div");
  const appliedHost = el("div");
  const briefingHost = el("div");

  const loadChangeSets = async () => {
    const [clarify, review] = await Promise.all([
      api("GET", "/v1/changesets?status=needs_clarification&limit=50"),
      api("GET", "/v1/changesets?status=pending_review&limit=50"),
    ]);
    const open = [...(clarify.changesets || []), ...(review.changesets || [])];
    if (!open.length) {
      setChildren(changesetsHost);
    } else {
      setChildren(
        changesetsHost,
        el("div", { class: "section-head" }, el("h3", null, `Needs Review (${open.length})`)),
        open.map((cs) => renderChangeSetCard(cs, refreshAll)),
      );
    }
    state.refreshBadge();
  };

  let showRecentApplied = false;
  const loadRecentApplied = async () => {
    if (!showRecentApplied) {
      setChildren(appliedHost);
      return;
    }
    const res = await api("GET", "/v1/changesets?status=applied&limit=10");
    const list = res.changesets || [];
    setChildren(
      appliedHost,
      list.length
        ? el("div", { class: "stack-sm" }, ...list.map((cs) => renderChangeSetCard(cs, refreshAll)))
        : el("p", { class: "hint" }, "No recent auto-applied ChangeSets."),
    );
  };

  const loadBriefing = async () => {
    const query = new URLSearchParams({ scope });
    if (scope === "context" && contextEntityId) {
      query.set("entity_id", contextEntityId);
    }
    const report = await api("GET", `/v1/briefing?${query}`);
    const entityIds = [];
    for (const t of [...report.due_triggers, ...report.context_triggers]) {
      if (t.context_entity_id) entityIds.push(t.context_entity_id);
      for (const e of t.linked_entities || []) entityIds.push(e);
    }
    await resolveEntityTitles(entityIds);

    const sections = [];
    if (report.due_triggers.length) {
      sections.push(
        el("div", { class: "section-head" }, el("h3", null, `Due & Upcoming (${report.due_triggers.length})`)),
        ...report.due_triggers.map((t) => renderTriggerCard(t, refreshAll)),
      );
    }
    if (report.context_triggers.length) {
      sections.push(
        el("div", { class: "section-head" }, el("h3", null, `Context Reminders (${report.context_triggers.length})`)),
        ...report.context_triggers.map((t) => renderTriggerCard(t, refreshAll)),
      );
    }
    if (report.drift_warnings.length) {
      sections.push(
        el("div", { class: "section-head" }, el("h3", null, `Check-in Nudges (${report.drift_warnings.length})`)),
        ...report.drift_warnings.map((d) =>
          el(
            "article",
            { class: "card row-inline between" },
            el(
              "div",
              null,
              el("strong", null, entryLink(d.entity_id, d.entity_title || d.entity_id)),
              el("div", { class: "hint" }, `Last activity ${formatTimestamp(d.last_activity_at)}`),
            ),
            badge(`${d.silence_days} days silent`, "warning"),
          ),
        ),
      );
    }
    if (report.stale_entries.length) {
      sections.push(
        el("div", { class: "section-head" }, el("h3", null, `Stale Entries (${report.stale_entries.length})`)),
        ...report.stale_entries.map((s) =>
          el(
            "article",
            { class: "card row-inline between" },
            el("strong", null, entryLink(s.entry_id, s.title || s.entry_id)),
            el("div", { class: "row-inline" }, badge(s.entry_type, "accent"), badge(`stale since ${s.stale_after}`, "warning")),
          ),
        ),
      );
    }

    if (!sections.length) {
      sections.push(emptyState("All clear for today", "No pending triggers, drift warnings, or stale entries."));
    }
    setChildren(briefingHost, sections);
    state.refreshBadge();
  };

  const refreshAll = async () => {
    await Promise.all([loadChangeSets(), loadBriefing(), loadRecentApplied()]);
  };

  // Scope segmented switch
  const contextPicker = entityPicker("", {
    placeholder: "Filter by entity…",
    onSelect: (hit) => {
      contextEntityId = hit.entry_id;
      loadBriefing();
    },
  });
  contextPicker.element.hidden = true;
  contextPicker.input.addEventListener("change", () => {
    contextEntityId = contextPicker.input.value.trim();
    if (!contextEntityId || contextEntityId.startsWith("ent_")) {
      loadBriefing();
    }
  });

  const scopeBtns = [
    ["today", "Today"],
    ["week", "This Week"],
    ["context", "By Context"],
  ].map(([val, label]) => {
    const btn = el(
      "button",
      {
        type: "button",
        "aria-pressed": String(val === scope),
        onclick: () => {
          scope = val;
          for (const b of scopeBtns) b.setAttribute("aria-pressed", String(b === btn));
          contextPicker.element.hidden = scope !== "context";
          loadBriefing();
        },
      },
      label,
    );
    return btn;
  });

  const recentBtn = el(
    "button",
    {
      type: "button",
      class: "link text-sm",
      onclick: async () => {
        showRecentApplied = !showRecentApplied;
        recentBtn.textContent = showRecentApplied ? "Hide recent applied" : "Recent applied (Undo)";
        await loadRecentApplied();
      },
    },
    "Recent applied (Undo)",
  );

  const newTriggerBtn = el(
    "button",
    {
      type: "button",
      class: "small",
      onclick: () => openNewTriggerModal(refreshAll),
    },
    svgIcon("plus", 14),
    "New Trigger",
  );

  await refreshAll();

  return el(
    "div",
    { class: "stack" },
    viewHeader("Today", "Capture thoughts, receipts, or voice notes, review staged changes, and check what needs attention."),
    quickCaptureCard(refreshAll),
    changesetsHost,
    el("div", { class: "row-inline end" }, recentBtn),
    appliedHost,
    el(
      "div",
      { class: "row-inline between mt-sm" },
      el("div", { class: "segmented", role: "group", "aria-label": "Briefing scope" }, scopeBtns),
      newTriggerBtn,
    ),
    contextPicker.element,
    briefingHost,
  );
}
